//go:build !windows

package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/rand"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func TestComparisonResourceParsing(t *testing.T) {
	status := "Name:\tartifact-fs\nVmRSS:\t2048 kB\nVmHWM:\t4096 kB\nVmSize:\t8192 kB\nThreads:\t7\n"
	got, err := parseComparisonStatus(status)
	if err != nil {
		t.Fatal(err)
	}
	if got.RSSBytes != 2097152 || got.PeakRSSBytes != 4194304 || got.VirtualBytes != 8388608 || got.Threads != 7 {
		t.Fatalf("resource snapshot = %+v", got)
	}
	if _, err := parseComparisonStatus("Name:\tprocess-gone\n"); err == nil {
		t.Fatal("incomplete resource status accepted")
	}
	user, system, err := parseComparisonCPU("42 (artifact fs worker) S 1 2 3 4 5 6 7 8 9 10 111 222 0 0")
	if err != nil || user != 111 || system != 222 {
		t.Fatalf("CPU ticks = %d, %d, %v", user, system, err)
	}
	if _, _, err := parseComparisonCPU("broken"); err == nil {
		t.Fatal("malformed CPU stats accepted")
	}
}

type comparisonResource struct {
	PID                                   int
	RSSBytes, PeakRSSBytes, VirtualBytes  int64
	Threads, FileDescriptors, OwnedMounts int
	UserCPUTicks, SystemCPUTicks          uint64
}

func parseComparisonStatus(data string) (comparisonResource, error) {
	var result comparisonResource
	seen := make(map[string]bool)
	for line := range strings.SplitSeq(data, "\n") {
		fields := strings.Fields(line)
		if len(fields) < 2 {
			continue
		}
		var target *int64
		switch fields[0] {
		case "VmRSS:":
			target = &result.RSSBytes
		case "VmHWM:":
			target = &result.PeakRSSBytes
		case "VmSize:":
			target = &result.VirtualBytes
		case "Threads:":
			value, err := strconv.Atoi(fields[1])
			if err != nil {
				return result, err
			}
			result.Threads = value
			seen[fields[0]] = true
		}
		if target != nil {
			if len(fields) != 3 || fields[2] != "kB" {
				return result, fmt.Errorf("unexpected /proc status units: %q", line)
			}
			value, err := strconv.ParseInt(fields[1], 10, 64)
			if err != nil {
				return result, err
			}
			*target = value * 1024
			seen[fields[0]] = true
		}
	}
	if len(seen) != 4 {
		return result, fmt.Errorf("incomplete process resource status: found %d of 4 fields", len(seen))
	}
	return result, nil
}

func parseComparisonCPU(data string) (uint64, uint64, error) {
	// comm can contain spaces and parentheses; fields after its last closing
	// parenthesis start at the documented third /proc/<pid>/stat field.
	end := strings.LastIndex(data, ")")
	if end < 0 {
		return 0, 0, fmt.Errorf("malformed process CPU statistics")
	}
	fields := strings.Fields(data[end+1:])
	if len(fields) < 13 {
		return 0, 0, fmt.Errorf("incomplete process CPU statistics")
	}
	user, err := strconv.ParseUint(fields[11], 10, 64)
	if err != nil {
		return 0, 0, err
	}
	system, err := strconv.ParseUint(fields[12], 10, 64)
	return user, system, err
}

func comparisonSnapshot(t *testing.T, repo *mountedE2ERepo) comparisonResource {
	t.Helper()
	pid := repo.daemonCmd.Process.Pid
	processDir := filepath.Join("/proc", strconv.Itoa(pid))
	status, err := os.ReadFile(filepath.Join(processDir, "status"))
	if err != nil {
		t.Fatalf("read daemon resources: %v", err)
	}
	result, err := parseComparisonStatus(string(status))
	if err != nil {
		t.Fatal(err)
	}
	result.PID = pid
	stat, err := os.ReadFile(filepath.Join(processDir, "stat"))
	if err != nil {
		t.Fatal(err)
	}
	result.UserCPUTicks, result.SystemCPUTicks, err = parseComparisonCPU(string(stat))
	if err != nil {
		t.Fatal(err)
	}
	fds, err := os.ReadDir(filepath.Join(processDir, "fd"))
	if err != nil {
		t.Fatal(err)
	}
	result.FileDescriptors = len(fds)
	mounts, err := os.ReadFile("/proc/self/mountinfo")
	if err != nil {
		t.Fatal(err)
	}
	for line := range strings.SplitSeq(string(mounts), "\n") {
		fields := strings.Fields(line)
		if len(fields) > 4 && strings.HasPrefix(fields[4], repo.mountDir+"/") {
			result.OwnedMounts++
		}
	}
	return result
}

type comparisonPhase struct {
	LatencyUnit                              string
	LatencySamplesNS                         []int64
	LatencyP50NS, LatencyP95NS, LatencyP99NS int64
	ThroughputBytesPerSecond                 float64
	Name                                     string
	Operations                               int
	ElapsedNS                                int64
	BytesRead, BytesWritten                  int64
	SHA256                                   string
	Before, After                            comparisonResource
}

type comparisonCycle struct {
	Cycle                      int
	ElapsedNS                  int64
	SHA256                     string
	Before, Mutated, Restarted comparisonResource
}

type comparisonReport struct {
	Kind, Backend, Binary, OS, Arch string
	StartedUTC                      string
	LogicalCPUs                     int
	CorpusFiles, CorpusFileBytes    int
	CorpusSHA256                    string
	ReadPasses, Cycles              int
	Phases                          []comparisonPhase
	Samples                         []comparisonCycle
	Failed                          bool
	Notes                           []string
}

func comparisonSetup(t *testing.T, flag string) {
	t.Helper()
	if os.Getenv(flag) != "1" {
		t.Skip("set " + flag + "=1 to run")
	}
	if runtime.GOOS != "linux" {
		t.Fatal("matched resource workloads require Linux /proc")
	}
	if selectedE2EBinary(t) == "" {
		t.Fatal("matched resource workloads require AFS_TEST_BINARY")
	}
	t.Setenv("AFS_RUN_E2E_TESTS", "1")
}

func comparisonOutput(t *testing.T, report *comparisonReport) {
	t.Helper()
	t.Cleanup(func() {
		report.Failed = t.Failed()
		data, err := json.MarshalIndent(report, "", "  ")
		if err != nil {
			t.Errorf("marshal comparison report: %v", err)
			return
		}
		dir := os.Getenv("AFS_TEST_ARTIFACT_DIR")
		if dir == "" {
			t.Logf("comparison report (set AFS_TEST_ARTIFACT_DIR to persist):\n%s", data)
			return
		}
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Errorf("create comparison artifact directory: %v", err)
			return
		}
		label := strings.Map(func(r rune) rune {
			if r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || r == '-' || r == '_' {
				return r
			}
			return '_'
		}, report.Backend)
		file, err := os.CreateTemp(dir, report.Kind+"-"+label+"-*.json")
		if err != nil {
			t.Errorf("create comparison report: %v", err)
			return
		}
		_, writeErr := file.Write(data)
		closeErr := file.Close()
		if writeErr != nil || closeErr != nil {
			t.Errorf("write comparison report: write=%v close=%v", writeErr, closeErr)
			return
		}
		t.Logf("comparison report: %s", file.Name())
	})
}

func newComparisonReport(kind, binary string) comparisonReport {
	label := os.Getenv("AFS_TEST_BACKEND")
	if label == "" {
		label = filepath.Base(binary)
	}
	return comparisonReport{
		Kind: kind, Backend: label, Binary: binary, OS: runtime.GOOS, Arch: runtime.GOARCH,
		StartedUTC: time.Now().UTC().Format(time.RFC3339), LogicalCPUs: runtime.NumCPU(),
		Notes: []string{
			"Elapsed times include mounted file operations, not fixture preparation or daemon startup unless explicitly measuring a restart cycle.",
			"RSS, peak RSS, descriptor counts, threads, and CPU ticks belong to the selected daemon PID; these observations have no arbitrary pass/fail thresholds.",
		},
	}
}

func comparisonPayload(index, size int) []byte {
	data := make([]byte, size)
	_, _ = rand.New(rand.NewSource(int64(91000 + index))).Read(data)
	return data
}

func TestComparisonBenchmark(t *testing.T) {
	comparisonSetup(t, "AFS_RUN_E2E_BENCH")
	const files, fileBytes, warmPasses, mutations = 64, 32 * 1024, 10, 32
	remote := createLocalTestRepo(t)
	work := filepath.Join(t.TempDir(), "corpus-work")
	run(t, "", "git", "clone", "--branch", "main", remote, work)
	if err := os.Mkdir(filepath.Join(work, "comparison-corpus"), 0o755); err != nil {
		t.Fatal(err)
	}
	corpusHash := sha256.New()
	corpus := make([][]byte, files)
	for i := range files {
		data := comparisonPayload(i, fileBytes)
		corpus[i] = data
		_, _ = corpusHash.Write(data)
		if err := os.WriteFile(filepath.Join(work, "comparison-corpus", fmt.Sprintf("%03d.bin", i)), data, 0o644); err != nil {
			t.Fatal(err)
		}
	}
	run(t, work, "git", "add", "comparison-corpus")
	run(t, work, "git", "-c", "user.name=E2E Comparison", "-c", "user.email=comparison@example.invalid", "commit", "-m", "deterministic comparison corpus")
	run(t, work, "git", "push", "origin", "main")
	t.Setenv("AFS_E2E_REPO", remote)
	repo := newMountedE2ERepo(t)
	report := newComparisonReport("comparison-benchmark", repo.binary)
	report.CorpusFiles, report.CorpusFileBytes, report.ReadPasses = files, fileBytes, warmPasses
	report.CorpusSHA256 = hex.EncodeToString(corpusHash.Sum(nil))
	report.Notes = append(report.Notes, "readcold is the first measured access through this mount; daemon startup or prefetch may warm files. ArtifactFS and host page caches are not forcibly cleared, so this is not guaranteed physical cold.", "Latency samples time a single read or a write/rename/read transaction. Phase elapsed time also includes byte validation and digest calculation. Percentiles use nearest-rank; throughput is total bytes read plus written divided by phase elapsed time.")
	comparisonOutput(t, &report)
	t.Cleanup(func() { repo.stop(t) })
	for _, phase := range []struct {
		name   string
		passes int
	}{{"readcold", 1}, {"readwarm", warmPasses}} {
		report.Phases = append(report.Phases, comparisonPhase{Name: phase.name, Operations: files * phase.passes, LatencyUnit: "single mounted read"})
		result := &report.Phases[len(report.Phases)-1]
		result.Before = comparisonSnapshot(t, repo)
		hash := sha256.New()
		start := time.Now()
		for range phase.passes {
			for i := range files {
				operationStart := time.Now()
				data, err := os.ReadFile(filepath.Join(repo.mountPath, "comparison-corpus", fmt.Sprintf("%03d.bin", i)))
				result.LatencySamplesNS = append(result.LatencySamplesNS, time.Since(operationStart).Nanoseconds())
				if err != nil {
					t.Fatal(err)
				}
				if !bytes.Equal(data, corpus[i]) {
					t.Fatalf("%s corpus file %d bytes differ", phase.name, i)
				}
				result.BytesRead += int64(len(data))
				_, _ = hash.Write(data)
			}
		}
		result.ElapsedNS = time.Since(start).Nanoseconds()
		result.SHA256 = hex.EncodeToString(hash.Sum(nil))
		result.After = comparisonSnapshot(t, repo)
		finalizeComparisonPhase(result)
	}
	mutationRoot := filepath.Join(repo.mountPath, "comparison-mutations")
	if err := os.Mkdir(mutationRoot, 0o755); err != nil {
		t.Fatal(err)
	}
	report.Phases = append(report.Phases, comparisonPhase{Name: "write-rename-read", Operations: mutations * 3, LatencyUnit: "write/rename/read transaction"})
	result := &report.Phases[len(report.Phases)-1]
	result.Before = comparisonSnapshot(t, repo)
	hash := sha256.New()
	start := time.Now()
	for i := range mutations {
		data := comparisonPayload(i, 4096)
		operationStart := time.Now()
		pending, destination := filepath.Join(mutationRoot, "pending"), filepath.Join(mutationRoot, fmt.Sprintf("value-%d", i%8))
		if err := os.WriteFile(pending, data, 0o644); err != nil {
			t.Fatal(err)
		}
		if err := unix.Rename(pending, destination); err != nil {
			t.Fatal(err)
		}
		read, err := os.ReadFile(destination)
		result.LatencySamplesNS = append(result.LatencySamplesNS, time.Since(operationStart).Nanoseconds())
		if err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(read, data) {
			t.Fatalf("mutation %d bytes differ", i)
		}
		result.BytesWritten += int64(len(data))
		result.BytesRead += int64(len(read))
		_, _ = hash.Write(read)
	}
	result.ElapsedNS = time.Since(start).Nanoseconds()
	result.SHA256 = hex.EncodeToString(hash.Sum(nil))
	result.After = comparisonSnapshot(t, repo)
	finalizeComparisonPhase(result)
}

func TestFilesystemStress(t *testing.T) {
	comparisonSetup(t, "AFS_RUN_STRESS")
	t.Setenv("AFS_E2E_REPO", "")
	cycles := 5
	if value := os.Getenv("AFS_STRESS_CYCLES"); value != "" {
		parsed, err := strconv.Atoi(value)
		if err != nil || parsed < 1 || parsed > 1000 {
			t.Fatalf("AFS_STRESS_CYCLES must be between 1 and 1000, got %q", value)
		}
		cycles = parsed
	}
	repo := newMountedE2ERepo(t)
	report := newComparisonReport("filesystem-stress", repo.binary)
	report.Cycles = cycles
	report.Notes = append(report.Notes, "Each cycle samples the old daemon before/after mutation and the replacement daemon after restart. CPU counters reset when PID changes; samples are observations, not leak thresholds.")
	comparisonOutput(t, &report)
	t.Cleanup(func() { repo.stop(t) })
	root := filepath.Join(repo.mountPath, "stress")
	if err := os.Mkdir(root, 0o755); err != nil {
		t.Fatal(err)
	}
	for i := range cycles {
		report.Samples = append(report.Samples, comparisonCycle{Cycle: i})
		sample := &report.Samples[len(report.Samples)-1]
		sample.Before = comparisonSnapshot(t, repo)
		start := time.Now()
		data := comparisonPayload(i, 4096)
		pending, destination := filepath.Join(root, "pending"), filepath.Join(root, "value")
		if err := os.WriteFile(pending, data, 0o644); err != nil {
			t.Fatal(err)
		}
		if err := unix.Rename(pending, destination); err != nil {
			t.Fatal(err)
		}
		if got, err := os.ReadFile(destination); err != nil || !bytes.Equal(got, data) {
			t.Fatalf("stress cycle %d mutation read: error=%v bytes_match=%t", i, err, bytes.Equal(got, data))
		}
		sample.Mutated = comparisonSnapshot(t, repo)
		repo.restart(t)
		if got, err := os.ReadFile(destination); err != nil || !bytes.Equal(got, data) {
			t.Fatalf("stress cycle %d persisted read: error=%v bytes_match=%t", i, err, bytes.Equal(got, data))
		}
		sample.ElapsedNS = time.Since(start).Nanoseconds()
		sample.Restarted = comparisonSnapshot(t, repo)
		digest := sha256.Sum256(data)
		sample.SHA256 = hex.EncodeToString(digest[:])
	}
}

func TestComparisonPhaseMetrics(t *testing.T) {
	phase := comparisonPhase{ElapsedNS: 1_000_000_000, BytesRead: 100, BytesWritten: 200, LatencySamplesNS: []int64{50, 10, 30, 20, 40}}
	finalizeComparisonPhase(&phase)
	if phase.ThroughputBytesPerSecond != 300 || phase.LatencyP50NS != 30 || phase.LatencyP95NS != 50 || phase.LatencyP99NS != 50 {
		t.Fatalf("phase metrics = %+v", phase)
	}
	if phase.LatencySamplesNS[0] != 50 {
		t.Fatal("latency summary reordered recorded observations")
	}
}

func finalizeComparisonPhase(phase *comparisonPhase) {
	if phase.ElapsedNS > 0 {
		phase.ThroughputBytesPerSecond = float64(phase.BytesRead+phase.BytesWritten) * 1e9 / float64(phase.ElapsedNS)
	}
	if len(phase.LatencySamplesNS) == 0 {
		return
	}
	sorted := slices.Clone(phase.LatencySamplesNS)
	slices.Sort(sorted)
	percentile := func(percent int) int64 { return sorted[(len(sorted)*percent+99)/100-1] }
	phase.LatencyP50NS, phase.LatencyP95NS, phase.LatencyP99NS = percentile(50), percentile(95), percentile(99)
}
