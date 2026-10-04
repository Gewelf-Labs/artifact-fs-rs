//go:build linux

package main

import (
	"context"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestInventoryRejectsMissingUnexpectedAndDuplicateCases(t *testing.T) {
	cases := []testCase{{Name: "module::reliability_one", TimeoutSeconds: 5}}
	for _, output := range []string{"", "module::reliability_two: test\n", "module::reliability_one: test\nmodule::reliability_two: test\n", "module::reliability_one: test\nmodule::reliability_one: test\n"} {
		if err := checkInventory(cases, output); err == nil {
			t.Fatalf("accepted incomplete or stale inventory %q", output)
		}
	}
	if err := checkInventory(cases, "module::reliability_one: test\nmodule::child_helper: test\n"); err != nil {
		t.Fatal(err)
	}
}

func TestResultRequiresOneExecutedPassingCase(t *testing.T) {
	for _, output := range []string{
		"test result: ok. 0 passed; 0 failed; 0 ignored;",
		"test result: ok. 0 passed; 0 failed; 1 ignored;",
		"test result: FAILED. 0 passed; 1 failed; 0 ignored;",
		"test result: ok. 2 passed; 0 failed; 0 ignored;",
		"running 1 test\n",
	} {
		if executedOne(output) {
			t.Fatalf("accepted nonpassing/incomplete test %q", output)
		}
	}
	if !executedOne("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 0.1s\n") {
		t.Fatal("rejected one executed test")
	}
}

func TestDeadlineTerminatesProcessGroupAndPreservesOutput(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 150*time.Millisecond)
	defer cancel()
	start := time.Now()
	result := runCommand(ctx, filepath.Join(t.TempDir(), "timeout.log"), exec.Command("sh", "-c", "echo checkpoint; sleep 60 & wait"))
	if !result.TimedOut || result.ExitCode == 0 || !strings.Contains(result.Output, "checkpoint") {
		t.Fatalf("unexpected timeout result: %+v", result)
	}
	if time.Since(start) > 3*time.Second {
		t.Fatal("deadline failed to kill the child holding stdout")
	}
}

func TestNewFuseMountsAreAttributedToTheCase(t *testing.T) {
	before := "1 0 0:1 / / rw - overlay overlay rw\n2 1 0:2 / /existing rw - fuse.artifact-fs existing rw\n"
	after := before + "3 1 0:3 / /new rw - fuse.artifact-fs new rw\n4 1 0:4 / /tmp rw - tmpfs tmpfs rw\n"
	got := addedFuseMounts(before, after)
	if len(got) != 1 || !strings.Contains(got[0], "/new") {
		t.Fatalf("wrong newly leaked mounts: %v", got)
	}
}

func TestExitedParentWithInheritedPipesCannotPass(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	result := runCommand(ctx, filepath.Join(t.TempDir(), "pipes.log"), exec.Command("sh", "-c", "sleep 60 & echo 'test result: ok. 1 passed; 0 failed; 0 ignored;'; exit 0"))
	if result.ExitCode == 0 || result.Error == "" {
		t.Fatalf("supervision error accepted as success: %+v", result)
	}
}
