//go:build linux

// reliability runs every declared fault gate in a separately supervised process.
package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"syscall"
	"time"
)

type testCase struct {
	Name           string `json:"name"`
	TimeoutSeconds int    `json:"timeout_seconds"`
}

type commandResult struct {
	ExitCode int    `json:"exit_code"`
	TimedOut bool   `json:"timed_out"`
	Output   string `json:"-"`
	Error    string `json:"error,omitempty"`
}

type testResult struct {
	Name           string   `json:"name"`
	Passed         bool     `json:"passed"`
	ElapsedSeconds float64  `json:"elapsed_seconds"`
	Log            string   `json:"log"`
	LeftoverMounts []string `json:"leftover_mounts,omitempty"`
	commandResult
}

func main() {
	manifest := flag.String("manifest", "tests/docker/reliability/cases.json", "required ignored Rust gates")
	artifacts := flag.String("artifacts", os.Getenv("AFS_TEST_ARTIFACT_DIR"), "retained output directory")
	flag.Parse()
	if err := run(*manifest, *artifacts); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run(manifest, artifacts string) error {
	if os.Geteuid() != 0 {
		return errors.New("reliability suite requires container root for real EBUSY unmount semantics; the permission gate drops its own child privileges")
	}
	if artifacts == "" {
		return errors.New("set AFS_TEST_ARTIFACT_DIR or -artifacts to retain fault evidence")
	}
	if err := os.MkdirAll(artifacts, 0o755); err != nil {
		return err
	}
	data, err := os.ReadFile(manifest)
	if err != nil {
		return err
	}
	var cases []testCase
	if err := json.Unmarshal(data, &cases); err != nil {
		return err
	}
	buildCtx, cancel := context.WithTimeout(context.Background(), 10*time.Minute)
	build := runCommand(buildCtx, filepath.Join(artifacts, "reliability-build.log"), exec.Command("cargo", "test", "--locked", "--lib", "--no-run", "--message-format=json"))
	cancel()
	if build.ExitCode != 0 {
		return fmt.Errorf("build Rust fault tests: %s\n%s", build.Error, build.Output)
	}
	var binary string
	scanner := bufio.NewScanner(strings.NewReader(build.Output))
	scanner.Buffer(make([]byte, 64*1024), 4*1024*1024)
	for scanner.Scan() {
		var event struct {
			Reason     string `json:"reason"`
			Executable string `json:"executable"`
			Target     struct {
				Name string   `json:"name"`
				Kind []string `json:"kind"`
			} `json:"target"`
		}
		if json.Unmarshal(scanner.Bytes(), &event) == nil && event.Reason == "compiler-artifact" && event.Target.Name == "artifact_fs" && event.Executable != "" {
			binary = event.Executable
		}
	}
	if err := scanner.Err(); err != nil {
		return err
	}
	if binary == "" {
		return errors.New("cargo did not report the artifact_fs library test executable")
	}
	listCtx, stop := context.WithTimeout(context.Background(), 10*time.Second)
	list := runCommand(listCtx, filepath.Join(artifacts, "reliability-inventory.log"), exec.Command(binary, "--list", "--ignored"))
	stop()
	if list.ExitCode != 0 {
		return fmt.Errorf("list Rust gates: %s", list.Output)
	}
	if err := checkInventory(cases, list.Output); err != nil {
		return err
	}
	var results []testResult
	failed := 0
	for i, entry := range cases {
		logName := fmt.Sprintf("reliability-%02d-%s.log", i+1, strings.ReplaceAll(entry.Name, "::", "-"))
		fmt.Printf("+ %s --exact %s --ignored --nocapture --test-threads=1 (deadline %ds)\n", binary, entry.Name, entry.TimeoutSeconds)
		beforeMounts, err := os.ReadFile("/proc/self/mountinfo")
		if err != nil {
			return err
		}
		ctx, cancel := context.WithTimeout(context.Background(), time.Duration(entry.TimeoutSeconds)*time.Second)
		start := time.Now()
		result := runCommand(ctx, filepath.Join(artifacts, logName), exec.Command(binary, "--exact", entry.Name, "--ignored", "--nocapture", "--test-threads=1"))
		cancel()
		afterMounts, err := os.ReadFile("/proc/self/mountinfo")
		if err != nil {
			return err
		}
		leftovers := addedFuseMounts(string(beforeMounts), string(afterMounts))
		passed := result.ExitCode == 0 && result.Error == "" && !result.TimedOut && executedOne(result.Output) && len(leftovers) == 0
		results = append(results, testResult{entry.Name, passed, time.Since(start).Seconds(), logName, leftovers, result})
		if !passed {
			failed++
		}
		fmt.Print(result.Output)
		for _, mount := range leftovers {
			fmt.Printf("FUSE mount survived gate: %s\n", mount)
		}
		fmt.Printf("gate=%s passed=%t timeout=%t exit=%d\n", entry.Name, passed, result.TimedOut, result.ExitCode)
		data, err := json.MarshalIndent(results, "", "  ")
		if err != nil {
			return err
		}
		if err := os.WriteFile(filepath.Join(artifacts, "reliability-results.json"), append(data, '\n'), 0o644); err != nil {
			return err
		}
	}
	if failed != 0 {
		return fmt.Errorf("%d/%d reliability gates failed; all gates were attempted", failed, len(cases))
	}
	return nil
}

func addedFuseMounts(before, after string) []string {
	known := make(map[string]bool)
	for line := range strings.SplitSeq(before, "\n") {
		known[line] = true
	}
	var added []string
	for line := range strings.SplitSeq(after, "\n") {
		_, fs, ok := strings.Cut(line, " - ")
		if ok && strings.HasPrefix(fs, "fuse") && !known[line] {
			added = append(added, line)
		}
	}
	return added
}

func checkInventory(cases []testCase, output string) error {
	if len(cases) == 0 {
		return errors.New("no reliability gates declared")
	}
	expected := make(map[string]bool)
	for _, entry := range cases {
		if !strings.Contains(entry.Name, "::reliability_") || entry.TimeoutSeconds < 1 || entry.TimeoutSeconds > 300 || expected[entry.Name] {
			return fmt.Errorf("invalid/duplicate reliability case: %+v", entry)
		}
		expected[entry.Name] = true
	}
	seen := make(map[string]bool)
	for line := range strings.SplitSeq(output, "\n") {
		name, ok := strings.CutSuffix(strings.TrimSpace(line), ": test")
		if !ok || !strings.Contains(name, "::reliability_") {
			continue
		}
		if !expected[name] || seen[name] {
			return fmt.Errorf("undeclared/duplicate reliability gate %q", name)
		}
		seen[name] = true
	}
	for name := range expected {
		if !seen[name] {
			return fmt.Errorf("required ignored reliability gate missing: %s", name)
		}
	}
	return nil
}

var onePass = regexp.MustCompile(`(?m)^test result: ok\. 1 passed; 0 failed; 0 ignored;`)

func executedOne(output string) bool { return onePass.MatchString(output) }

func runCommand(ctx context.Context, logPath string, cmd *exec.Cmd) commandResult {
	var output bytes.Buffer
	cmd.Stdout, cmd.Stderr = &output, &output
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	cmd.WaitDelay = 2 * time.Second
	result := commandResult{ExitCode: -1}
	if err := cmd.Start(); err != nil {
		result.Error = err.Error()
		return result
	}
	done := make(chan error, 1)
	go func() { done <- cmd.Wait() }()
	var err error
	select {
	case err = <-done:
	case <-ctx.Done():
		result.TimedOut = true
		// Kill the whole owned process group, including children retaining pipes.
		_ = syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL)
		err = <-done
	}
	result.ExitCode = cmd.ProcessState.ExitCode()
	if err != nil {
		result.Error = err.Error()
		// WaitDelay can fail after a zero-exit parent leaves inherited pipes open.
		// A supervision failure is never a passing test, regardless of its text.
		if result.ExitCode == 0 {
			result.ExitCode = 1
		}
		_ = syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL)
	}
	result.Output = output.String()
	if err := os.WriteFile(logPath, output.Bytes(), 0o644); err != nil {
		result.Error = fmt.Sprintf("%s; save log: %v", result.Error, err)
		result.ExitCode = -1
	}
	return result
}
