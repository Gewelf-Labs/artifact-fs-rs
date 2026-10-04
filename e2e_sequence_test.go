//go:build !windows

package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"math/rand"
	"os"
	"path/filepath"
	"reflect"
	"strconv"
	"testing"

	"golang.org/x/sys/unix"
)

func TestFilesystemSequenceComparatorRejectsDivergence(t *testing.T) {
	oracle := newSequenceFS(t.TempDir())
	actual := newSequenceFS(t.TempDir())
	defer oracle.close()
	defer actual.close()
	write := sequenceOp{Kind: "write", Path: "value", Data: []byte{0, 1, 255}, Mode: 0o644}
	oracle.apply(write)
	actual.apply(write)
	if err := compareSequence(oracle.observe(), actual.observe()); err != nil {
		t.Fatal(err)
	}

	actual.apply(sequenceOp{Kind: "write", Path: "value", Data: []byte{0, 2, 255}, Mode: 0o644})
	if err := compareSequence(oracle.observe(), actual.observe()); err == nil {
		t.Fatal("comparator accepted different content bytes")
	}
	read := sequenceOp{Kind: "read", Path: "value"}
	if err := compareSequence(oracle.apply(read), actual.apply(read)); err == nil {
		t.Fatal("comparator accepted different read results")
	}
	if err := compareSequence(oracle.apply(read), actual.apply(sequenceOp{Kind: "read", Path: "missing"})); err == nil {
		t.Fatal("comparator accepted different errno classes")
	}

	actual.apply(write)
	actual.apply(sequenceOp{Kind: "chmod", Path: "value", Mode: 0o755})
	if err := compareSequence(oracle.observe(), actual.observe()); err == nil {
		t.Fatal("comparator accepted different mode bits")
	}
	actual.apply(sequenceOp{Kind: "unlink", Path: "value"})
	actual.apply(sequenceOp{Kind: "symlink", Path: "value", Target: "missing"})
	if err := compareSequence(oracle.observe(), actual.observe()); err == nil {
		t.Fatal("comparator accepted file/symlink type divergence")
	}
}

func TestFilesystemSequenceNativeDescriptorLifecycle(t *testing.T) {
	fs := newSequenceFS(t.TempDir())
	defer fs.close()
	for _, op := range []sequenceOp{
		{Kind: "write", Path: "source", Data: []byte("source"), Mode: 0o644},
		{Kind: "write", Path: "dest", Data: []byte("old"), Mode: 0o644},
		{Kind: "open", Path: "dest", Handle: "old", Flags: os.O_RDWR},
		{Kind: "rename", Path: "source", Target: "dest"},
	} {
		if got := fs.apply(op); got.Errno != "" {
			t.Fatalf("%+v: %+v", op, got)
		}
	}
	if got := fs.apply(sequenceOp{Kind: "pread", Handle: "old", Length: 3}); !bytes.Equal(got.Data, []byte("old")) || got.Errno != "" {
		t.Fatalf("overwritten open descriptor = %+v, want old bytes", got)
	}
	fs.apply(sequenceOp{Kind: "pwrite", Handle: "old", Data: []byte("OLD")})
	if got := fs.apply(sequenceOp{Kind: "read", Path: "dest"}); !bytes.Equal(got.Data, []byte("source")) || got.Errno != "" {
		t.Fatalf("detached write changed replacement path: %+v", got)
	}
}

func TestFilesystemSequenceSeedReplays(t *testing.T) {
	a := generatedSequence(17, 100)
	if len(a) != 100 {
		t.Fatalf("generated %d steps, want 100", len(a))
	}
	if !reflect.DeepEqual(a, generatedSequence(17, 100)) {
		t.Fatal("same seed generated different operations")
	}
	if reflect.DeepEqual(a, generatedSequence(18, 100)) {
		t.Fatal("different seeds generated identical operations")
	}
}

func TestFilesystemSequenceNativeReplay(t *testing.T) {
	generated := append([]sequenceOp{
		{Kind: "mkdir", Path: "random", Mode: 0o755},
		{Kind: "mkdir", Path: "random/sub", Mode: 0o755},
	}, generatedSequence(20261004, 256)...)
	for _, operations := range [][]sequenceOp{descriptorSequence(), pathSequence(), directorySequence(), generated} {
		oracle, actual := newSequenceFS(t.TempDir()), newSequenceFS(t.TempDir())
		for index, op := range operations {
			if err := compareSequence(oracle.apply(op), actual.apply(op)); err != nil {
				t.Fatalf("step %d %+v: %v", index, op, err)
			}
			if err := compareSequence(oracle.observe(), actual.observe()); err != nil {
				t.Fatalf("step %d %+v: %v", index, op, err)
			}
		}
		oracle.close()
		actual.close()
	}
}

// Sequence results deliberately exclude filesystem-specific inode numbers,
// timestamps, ownership, and directory sizes. Errnos remain exact: ESTALE/EIO
// must not be mistaken for ENOENT or another expected path error.
type sequenceOp struct {
	Kind, Path, Target, Handle string
	Data                       []byte
	Mode                       uint32
	Flags, Length              int
	Offset                     int64
}

type sequenceMetadata struct {
	Mode uint32
	Size int64
}

type sequenceResult struct {
	Errno string
	Data  []byte
	Count int
	Info  *sequenceMetadata
	Names []string
}

type sequenceNode struct {
	Path, Target, Errno string
	Info                *sequenceMetadata
	Data                []byte
}

type sequenceObservation struct {
	Tree    []sequenceNode
	Handles map[string][2]sequenceResult // fstat, then pread without changing offset
}

type sequenceFS struct {
	root    string
	handles map[string]*os.File
}

func newSequenceFS(root string) *sequenceFS {
	return &sequenceFS{root: root, handles: make(map[string]*os.File)}
}

func (s *sequenceFS) close() {
	for name, file := range s.handles {
		_ = file.Close()
		delete(s.handles, name)
	}
}

func sequenceErrno(err error) string {
	if err == nil {
		return ""
	}
	if errors.Is(err, io.EOF) {
		return "EOF"
	}
	if errno, ok := errors.AsType[unix.Errno](err); ok {
		return fmt.Sprintf("%d:%s", errno, errno.Error())
	}
	return err.Error()
}

func sequenceInfo(info os.FileInfo) *sequenceMetadata {
	if info == nil {
		return nil
	}
	value := &sequenceMetadata{Mode: uint32(info.Mode().Type() | info.Mode().Perm())}
	if !info.IsDir() {
		value.Size = info.Size()
	}
	return value
}

func (s *sequenceFS) apply(op sequenceOp) sequenceResult {
	path := filepath.Join(s.root, op.Path)
	var result sequenceResult
	var err error
	switch op.Kind {
	case "mkdir":
		err = os.Mkdir(path, os.FileMode(op.Mode))
	case "write":
		err = os.WriteFile(path, op.Data, os.FileMode(op.Mode))
	case "append":
		var file *os.File
		file, err = os.OpenFile(path, os.O_WRONLY|os.O_APPEND, 0)
		if err == nil {
			result.Count, err = file.Write(op.Data)
			closeErr := file.Close()
			if err == nil {
				err = closeErr
			}
		}
	case "read":
		result.Data, err = os.ReadFile(path)
	case "lstat":
		var info os.FileInfo
		info, err = os.Lstat(path)
		result.Info = sequenceInfo(info)
	case "readdir":
		var entries []os.DirEntry
		entries, err = os.ReadDir(path)
		for _, entry := range entries {
			result.Names = append(result.Names, entry.Name())
		}
	case "rename":
		err = unix.Rename(path, filepath.Join(s.root, op.Target))
	case "unlink":
		err = unix.Unlink(path)
	case "rmdir":
		err = unix.Rmdir(path)
	case "symlink":
		err = os.Symlink(op.Target, path)
	case "readlink":
		var target string
		target, err = os.Readlink(path)
		result.Data = []byte(target)
	case "chmod":
		err = os.Chmod(path, os.FileMode(op.Mode))
	case "truncate":
		err = os.Truncate(path, op.Offset)
	case "open":
		if s.handles[op.Handle] != nil {
			panic("sequence opens an occupied handle slot: " + op.Handle)
		}
		var file *os.File
		file, err = os.OpenFile(path, op.Flags, os.FileMode(op.Mode))
		if err == nil {
			s.handles[op.Handle] = file
		}
	case "close", "fstat", "pread", "pwrite", "ftruncate", "sync":
		file := s.handles[op.Handle]
		if file == nil {
			panic("sequence uses an unknown handle: " + op.Handle)
		}
		switch op.Kind {
		case "close":
			err = file.Close()
			delete(s.handles, op.Handle)
		case "fstat":
			var info os.FileInfo
			info, err = file.Stat()
			result.Info = sequenceInfo(info)
		case "pread":
			data := make([]byte, op.Length)
			result.Count, err = file.ReadAt(data, op.Offset)
			result.Data = data[:result.Count]
		case "pwrite":
			result.Count, err = file.WriteAt(op.Data, op.Offset)
		case "ftruncate":
			err = file.Truncate(op.Offset)
		case "sync":
			err = file.Sync()
		}
	case "restart": // Process lifecycle is supplied by the mounted replay driver.
	default:
		panic("unknown filesystem sequence operation: " + op.Kind)
	}
	result.Errno = sequenceErrno(err)
	return result
}

func (s *sequenceFS) observe() sequenceObservation {
	observed := sequenceObservation{Handles: make(map[string][2]sequenceResult)}
	_ = filepath.WalkDir(s.root, func(path string, entry fs.DirEntry, walkErr error) error {
		rel, err := filepath.Rel(s.root, path)
		if err != nil {
			panic(err)
		}
		if rel == "." && walkErr == nil {
			return nil
		}
		node := sequenceNode{Path: filepath.ToSlash(rel), Errno: sequenceErrno(walkErr)}
		if walkErr == nil {
			info, err := entry.Info()
			node.Info, node.Errno = sequenceInfo(info), sequenceErrno(err)
			if err == nil {
				switch {
				case info.Mode().IsRegular():
					node.Data, err = os.ReadFile(path)
				case info.Mode()&os.ModeSymlink != 0:
					node.Target, err = os.Readlink(path)
				}
				node.Errno = sequenceErrno(err)
			}
		}
		observed.Tree = append(observed.Tree, node)
		return nil
	})
	for name := range s.handles {
		observed.Handles[name] = [2]sequenceResult{
			s.apply(sequenceOp{Kind: "fstat", Handle: name}),
			s.apply(sequenceOp{Kind: "pread", Handle: name, Length: 4096}),
		}
	}
	return observed
}

func compareSequence(want, got any) error {
	if reflect.DeepEqual(want, got) {
		return nil
	}
	oracle, _ := json.Marshal(want)
	mounted, _ := json.Marshal(got)
	return fmt.Errorf("filesystem sequence mismatch:\noracle: %s\nactual: %s", oracle, mounted)
}

func descriptorSequence() []sequenceOp {
	return []sequenceOp{
		{Kind: "mkdir", Path: "fixed", Mode: 0o755},
		{Kind: "write", Path: "fixed/source", Data: []byte("source\x00bytes"), Mode: 0o644},
		{Kind: "write", Path: "fixed/destination", Data: []byte("old\xffbytes"), Mode: 0o644},
		{Kind: "open", Path: "fixed/source", Handle: "source", Flags: os.O_RDWR},
		{Kind: "open", Path: "fixed/destination", Handle: "displaced", Flags: os.O_RDWR},
		{Kind: "rename", Path: "fixed/source", Target: "fixed/destination"},
		{Kind: "fstat", Handle: "displaced"},
		{Kind: "pread", Handle: "displaced", Length: 32},
		{Kind: "pwrite", Handle: "displaced", Data: []byte("OLD")},
		{Kind: "read", Path: "fixed/destination"},
		{Kind: "pwrite", Handle: "source", Data: []byte("SOURCE")},
		{Kind: "ftruncate", Handle: "displaced", Offset: 5},
		{Kind: "unlink", Path: "fixed/destination"},
		{Kind: "pread", Handle: "source", Length: 32},
		{Kind: "write", Path: "fixed/destination", Data: []byte("new pathname"), Mode: 0o644},
		{Kind: "pwrite", Handle: "source", Data: []byte("DETACHED")},
		{Kind: "sync", Handle: "source"},
		{Kind: "read", Path: "fixed/destination"},
		{Kind: "close", Handle: "displaced"},
		{Kind: "close", Handle: "source"},
	}
}

func pathSequence() []sequenceOp {
	return []sequenceOp{
		{Kind: "mkdir", Path: "fixed", Mode: 0o755},
		{Kind: "write", Path: "fixed/destination", Data: []byte("new pathname"), Mode: 0o644},
		{Kind: "symlink", Path: "fixed/link", Target: "destination"},
		{Kind: "readlink", Path: "fixed/link"},
		{Kind: "rename", Path: "fixed", Target: "moved"},
		{Kind: "read", Path: "moved/link"},
		{Kind: "chmod", Path: "moved/destination", Mode: 0o755},
		{Kind: "restart"},
		{Kind: "read", Path: "moved/link"},
		{Kind: "readlink", Path: "moved/link"},
	}
}

func directorySequence() []sequenceOp {
	return []sequenceOp{
		{Kind: "mkdir", Path: "moved", Mode: 0o755},
		{Kind: "write", Path: "moved/destination", Data: []byte("new pathname"), Mode: 0o755},
		{Kind: "mkdir", Path: "tree", Mode: 0o755},
		{Kind: "mkdir", Path: "tree/child", Mode: 0o755},
		{Kind: "write", Path: "tree/child/value", Data: []byte("nested"), Mode: 0o644},
		{Kind: "open", Path: "tree/child/value", Handle: "nested", Flags: os.O_RDWR},
		{Kind: "rename", Path: "tree", Target: "renamed-tree"},
		{Kind: "pwrite", Handle: "nested", Offset: 6, Data: []byte(" moved")},
		{Kind: "read", Path: "renamed-tree/child/value"},
		{Kind: "close", Handle: "nested"},
		{Kind: "mkdir", Path: "empty", Mode: 0o755},
		{Kind: "rename", Path: "renamed-tree", Target: "empty"},
		{Kind: "readdir", Path: "empty"},
		{Kind: "unlink", Path: "empty"},
		{Kind: "rmdir", Path: "empty"},
		{Kind: "rename", Path: "moved/destination", Target: "empty"},
		{Kind: "rename", Path: "empty", Target: "moved/destination"},
		{Kind: "rename", Path: "empty", Target: "empty/child"},
		{Kind: "mkdir", Path: "moved/destination", Mode: 0o755},
		{Kind: "open", Path: "moved/destination", Handle: "exclusive", Flags: os.O_RDWR | os.O_CREATE | os.O_EXCL, Mode: 0o644},
		{Kind: "truncate", Path: "moved/destination", Offset: 24},
		{Kind: "restart"},
		{Kind: "read", Path: "moved/destination"},
		{Kind: "read", Path: "empty/child/value"},
	}
}

func generatedSequence(seed int64, steps int) []sequenceOp {
	rng := rand.New(rand.NewSource(seed))
	paths := []string{"random/a", "random/b", "random/c", "random/d", "random/sub/a", "random/sub/b", "random/missing/child"}
	ops := make([]sequenceOp, 0, steps)
	for range steps {
		op := sequenceOp{Path: paths[rng.Intn(len(paths))]}
		switch rng.Intn(12) {
		case 0, 1:
			op.Kind, op.Mode = "write", 0o644
			if rng.Intn(2) == 0 {
				op.Kind = "append"
			}
			op.Data = make([]byte, 1+rng.Intn(24))
			_, _ = rng.Read(op.Data)
		case 2:
			op.Kind = "read"
		case 3:
			op.Kind, op.Target = "rename", paths[rng.Intn(len(paths))]
		case 4:
			op.Kind = "unlink"
		case 5:
			op.Kind, op.Offset = "truncate", int64(rng.Intn(32))
		case 6:
			op.Kind, op.Mode = "chmod", 0o644
			if rng.Intn(2) == 0 {
				op.Mode = 0o755
			}
		case 7:
			op.Kind, op.Target = "symlink", []string{"a", "sub/a", "missing-target"}[rng.Intn(3)]
		case 8:
			op.Kind, op.Mode = "mkdir", 0o755
		case 9:
			op.Kind = "rmdir"
		case 10:
			op.Kind = "lstat"
		case 11:
			op.Kind = "readdir"
		}
		ops = append(ops, op)
	}
	return ops
}

type sequenceEvent struct {
	Operation                sequenceOp
	Oracle, Actual           sequenceResult
	OracleState, ActualState *sequenceObservation
}

type sequenceTranscript struct {
	PendingIndex     int
	Finished, Failed bool
	Seed             int64
	Steps            int
	Scenario         string
	Backend          string
	Operations       []sequenceOp
	Events           []sequenceEvent
	Failure          string
}

func TestE2EFilesystemSequences(t *testing.T) {
	if os.Getenv("AFS_RUN_E2E_TESTS") != "1" {
		t.Skip("set AFS_RUN_E2E_TESTS=1 to run")
	}
	skipIfNoFUSE(t)
	seed, steps := int64(20261004), 64
	if value := os.Getenv("AFS_SEQUENCE_SEED"); value != "" {
		parsed, err := strconv.ParseInt(value, 10, 64)
		if err != nil {
			t.Fatalf("AFS_SEQUENCE_SEED: %v", err)
		}
		seed = parsed
	}
	if value := os.Getenv("AFS_SEQUENCE_STEPS"); value != "" {
		parsed, err := strconv.Atoi(value)
		if err != nil || parsed < 0 || parsed > 10000 {
			t.Fatalf("AFS_SEQUENCE_STEPS must be between 0 and 10000, got %q", value)
		}
		steps = parsed
	}
	generated := append([]sequenceOp{
		{Kind: "mkdir", Path: "random", Mode: 0o755},
		{Kind: "mkdir", Path: "random/sub", Mode: 0o755},
		{Kind: "write", Path: "random/a", Data: []byte{0, 1, 255}, Mode: 0o644},
		{Kind: "write", Path: "random/b", Data: []byte("seeded"), Mode: 0o644},
	}, generatedSequence(seed, steps)...)
	for _, scenario := range []struct {
		name string
		ops  []sequenceOp
	}{
		{"descriptor_lifecycle", descriptorSequence()},
		{"symlinks_and_restart", pathSequence()},
		{"directories_and_restart", directorySequence()},
		{"seeded", generated},
	} {
		t.Run(scenario.name, func(t *testing.T) {
			runFilesystemSequence(t, seed, steps, scenario.name, scenario.ops)
		})
	}
	// This root-run suite checks mode metadata, not permission enforcement.
	// Permission-denied behavior requires a separate non-root test process.
}

func runFilesystemSequence(t *testing.T, seed int64, steps int, scenario string, operations []sequenceOp) {
	t.Helper()
	repo := newMountedE2ERepo(t)
	root := filepath.Join(repo.mountPath, "filesystem-sequence")
	if err := os.Mkdir(root, 0o755); err != nil {
		t.Fatal(err)
	}
	oracle, actual := newSequenceFS(t.TempDir()), newSequenceFS(root)
	defer oracle.close()
	defer actual.close()
	transcript := sequenceTranscript{Seed: seed, Steps: steps, Scenario: scenario, Backend: repo.binary, Operations: operations}
	if transcript.Backend == "" {
		transcript.Backend = "go-in-process"
	}
	t.Logf("filesystem sequence scenario=%s seed=%d generated_steps=%d operations=%d backend=%s", scenario, seed, steps, len(operations), transcript.Backend)
	transcript.PendingIndex = -1
	artifactPath := ""
	if dir := os.Getenv("AFS_TEST_ARTIFACT_DIR"); dir != "" {
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatal(err)
		}
		prefix := fmt.Sprintf("filesystem-sequence-%s-%s-seed-%d-", filepath.Base(transcript.Backend), scenario, seed)
		file, err := os.CreateTemp(dir, prefix+"*.json")
		if err != nil {
			t.Fatal(err)
		}
		artifactPath = file.Name()
		if err := file.Close(); err != nil {
			t.Fatal(err)
		}
		if err := checkpointSequence(artifactPath, &transcript); err != nil {
			t.Fatal(err)
		}
		t.Logf("sequence checkpoint: %s", artifactPath)
	}
	t.Cleanup(func() {
		transcript.Finished, transcript.Failed = true, t.Failed()
		if artifactPath != "" {
			if err := checkpointSequence(artifactPath, &transcript); err != nil {
				t.Errorf("final sequence checkpoint: %v", err)
			}
			return
		}
		if t.Failed() {
			data, err := json.MarshalIndent(transcript, "", "  ")
			if err != nil {
				t.Errorf("marshal failing sequence: %v", err)
				return
			}
			t.Logf("failing sequence transcript (set AFS_TEST_ARTIFACT_DIR to persist):\n%s", data)
		}
	})
	// Stop before finalizing the transcript so shutdown failures are recorded.
	t.Cleanup(func() { repo.stop(t) })
	for index, op := range operations {
		transcript.Events = append(transcript.Events, sequenceEvent{Operation: op})
		event := &transcript.Events[len(transcript.Events)-1]
		transcript.PendingIndex = index
		// Checkpoint before either filesystem call: go test's timeout exits
		// without running cleanup, so the last attempted operation must exist.
		if artifactPath != "" {
			if err := checkpointSequence(artifactPath, &transcript); err != nil {
				t.Fatal(err)
			}
		}
		event.Oracle = oracle.apply(op)
		if op.Kind == "restart" {
			if len(actual.handles) != 0 || len(oracle.handles) != 0 {
				t.Fatal("restart sequence must close handles first")
			}
			repo.restart(t)
		}
		event.Actual = actual.apply(op)
		failure := compareSequence(event.Oracle, event.Actual)
		oracleState, actualState := oracle.observe(), actual.observe()
		if failure == nil {
			failure = compareSequence(oracleState, actualState)
		}
		if failure != nil {
			event.OracleState, event.ActualState = &oracleState, &actualState
			transcript.Failure = fmt.Sprintf("scenario=%s seed=%d step=%d operation=%+v: %v", scenario, seed, index, op, failure)
			t.Fatal(transcript.Failure)
		}
		transcript.PendingIndex = -1
	}
	if artifactPath != "" {
		if err := checkpointSequence(artifactPath, &transcript); err != nil {
			t.Fatal(err)
		}
	}
}

func TestFilesystemSequenceCheckpoint(t *testing.T) {
	path := filepath.Join(t.TempDir(), "sequence.json")
	transcript := sequenceTranscript{
		Seed: 17, Scenario: "checkpoint", PendingIndex: 2,
		Operations: []sequenceOp{{Kind: "write", Path: "value", Data: []byte{0, 255}}},
		Events:     []sequenceEvent{{Operation: sequenceOp{Kind: "read", Path: "old"}, Oracle: sequenceResult{Data: []byte("prior")}}},
	}
	if err := checkpointSequence(path, &transcript); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var got sequenceTranscript
	if err := json.Unmarshal(data, &got); err != nil {
		t.Fatal(err)
	}
	if got.Seed != 17 || got.PendingIndex != 2 || got.Scenario != "checkpoint" || !bytes.Equal(got.Events[0].Oracle.Data, []byte("prior")) || !bytes.Equal(got.Operations[0].Data, []byte{0, 255}) {
		t.Fatalf("checkpoint lost pending intent or previous output: %+v", got)
	}
	transcript.Finished, transcript.PendingIndex = true, -1
	if err := checkpointSequence(path, &transcript); err != nil {
		t.Fatal(err)
	}
	data, err = os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(data, &got); err != nil || !got.Finished || got.PendingIndex != -1 {
		t.Fatalf("final checkpoint not published: %+v error=%v", got, err)
	}
}

func checkpointSequence(path string, transcript *sequenceTranscript) error {
	data, err := json.MarshalIndent(transcript, "", "  ")
	if err != nil {
		return err
	}
	file, err := os.CreateTemp(filepath.Dir(path), ".sequence-checkpoint-*.tmp")
	if err != nil {
		return err
	}
	defer os.Remove(file.Name())
	if _, err := file.Write(data); err != nil {
		_ = file.Close()
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	// Same-directory rename publishes an entire valid JSON checkpoint at once.
	return os.Rename(file.Name(), path)
}
