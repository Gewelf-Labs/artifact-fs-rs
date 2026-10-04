//go:build !windows

package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"testing"
	"time"
)

// Git blob output remains bytes, including staged binary data and NUL records.
func interchangeGitOutput(dir string, input []byte, args ...string) ([]byte, error) {
	cmd := exec.Command("git", gitArgsWithSafeDirectory(dir, args...)...)
	cmd.Dir = dir
	if input != nil {
		cmd.Stdin = bytes.NewReader(input)
	}
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if err := cmd.Run(); err != nil {
		return nil, fmt.Errorf("git %v: %w: %s", args, err, stderr.Bytes())
	}
	return stdout.Bytes(), nil
}

func interchangeGit(t *testing.T, dir string, input []byte, args ...string) []byte {
	t.Helper()
	output, err := interchangeGitOutput(dir, input, args...)
	if err != nil {
		t.Fatal(err)
	}
	return output
}

func TestCrossImplementationStateRejectsIndexReset(t *testing.T) {
	root := t.TempDir()
	interchangeGit(t, root, nil, "init")
	path := filepath.Join(root, "README.md")
	if err := os.WriteFile(path, []byte("baseline\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	interchangeGit(t, root, nil, "add", "README.md")
	interchangeGit(t, root, nil, "-c", "user.name=Interchange", "-c", "user.email=interchange@example.invalid", "commit", "-m", "baseline")
	staged := []byte{'s', 't', 'a', 'g', 'e', 'd', 0, 255}
	if err := os.WriteFile(path, staged, 0o644); err != nil {
		t.Fatal(err)
	}
	interchangeGit(t, root, nil, "add", "README.md")
	entries := interchangeGit(t, root, nil, "ls-files", "--stage", "-z")
	tree := interchangeGit(t, root, nil, "write-tree")
	if err := checkInterchangeIndex(root, staged, entries, tree); err != nil {
		t.Fatal(err)
	}
	interchangeGit(t, root, nil, "reset", "HEAD", "--", "README.md")
	if err := checkInterchangeIndex(root, staged, entries, tree); err == nil {
		t.Fatal("interchange validation accepted a reset index although working bytes survived")
	}
	got, err := os.ReadFile(path)
	if err != nil || !bytes.Equal(got, staged) {
		t.Fatalf("negative control changed working bytes: %v", err)
	}
}

func checkInterchangeIndex(dir string, staged, entries, tree []byte) error {
	for _, check := range []struct {
		name string
		args []string
		want []byte
	}{
		{"staged README bytes", []string{"show", ":README.md"}, staged},
		{"index entries (mode, object, stage, path)", []string{"ls-files", "--stage", "-z"}, entries},
		{"staged tree", []string{"write-tree"}, tree},
	} {
		got, err := interchangeGitOutput(dir, nil, check.args...)
		if err != nil {
			return err
		}
		if !bytes.Equal(got, check.want) {
			return fmt.Errorf("%s changed: got %x want %x", check.name, got, check.want)
		}
	}
	return nil
}

type interchangeState struct {
	StagedREADME, WorkingREADME, UntrackedData, NestedData []byte
	IndexEntries, IndexTree, HEAD, HeadRef, LocalRefs      []byte
	CleanFiles                                             map[string][]byte
	SymlinkTarget                                          string
}

type interchangeJournal struct {
	Direction            string
	GoBinary, RustBinary string
	StateRoot            string
	Phases               []string
	States               map[string]*interchangeState
	Finished, Failed     bool
}

func TestCrossImplementationRestart(t *testing.T) {
	if os.Getenv("AFS_RUN_INTERCHANGE") != "1" {
		t.Skip("set AFS_RUN_INTERCHANGE=1 to run")
	}
	// An explicitly requested handoff must fail if its environment cannot run;
	// it must not be recorded as successful because a nested mount test skipped.
	if runtime.GOOS != "linux" {
		t.Fatal("cross-implementation restart currently requires Linux /dev/fuse")
	}
	if _, err := os.Stat("/dev/fuse"); err != nil {
		t.Fatalf("cross-implementation restart requires /dev/fuse: %v", err)
	}
	goBinary, err := validateE2EBinary(os.Getenv("AFS_TEST_GO_BINARY"))
	if err != nil {
		t.Fatalf("AFS_TEST_GO_BINARY: %v", err)
	}
	rustBinary, err := validateE2EBinary(os.Getenv("AFS_TEST_RUST_BINARY"))
	if err != nil {
		t.Fatalf("AFS_TEST_RUST_BINARY: %v", err)
	}
	if goBinary == rustBinary {
		t.Fatal("Go and Rust handoffs require distinct executable paths")
	}
	t.Setenv("AFS_RUN_E2E_TESTS", "1")
	t.Setenv("AFS_E2E_REPO", "") // Handoffs always use the owned local fixture.
	for _, direction := range []struct{ name, first, second string }{
		{"go_rust_go", goBinary, rustBinary},
		{"rust_go_rust", rustBinary, goBinary},
	} {
		t.Run(direction.name, func(t *testing.T) {
			t.Setenv("AFS_TEST_BINARY", direction.first)
			repo := newMountedE2ERepo(t)
			journal := interchangeJournal{
				Direction: direction.name, GoBinary: goBinary, RustBinary: rustBinary,
				StateRoot: repo.root, States: make(map[string]*interchangeState),
			}
			record := recordInterchange(t, &journal)
			// This executes before journal cleanup, making shutdown errors visible.
			t.Cleanup(func() { repo.stop(t) })
			clean := make(map[string][]byte)
			for _, path := range []string{"SECURITY.md", "packages/wrangler/nested/deep/config.json"} {
				clean[path] = interchangeGit(t, repo.mountPath, nil, "show", "HEAD:"+path)
			}
			record("mutate first implementation")
			initial := mutateInterchange(t, repo.mountPath, "first", "README.md", clean)
			journal.States["first"] = initial
			assertInterchange(t, repo, initial)

			record("handoff to second implementation")
			switchInterchange(t, repo, direction.second)
			assertInterchange(t, repo, initial)
			record("mutate second implementation")
			updated := mutateInterchange(t, repo.mountPath, "second", "handoff-untracked.bin", clean)
			journal.States["second"] = updated
			assertInterchange(t, repo, updated)

			record("handoff back to first implementation")
			switchInterchange(t, repo, direction.first)
			assertInterchange(t, repo, updated)
			record("return handoff verified")
		})
	}
}

func switchInterchange(t *testing.T, repo *mountedE2ERepo, binary string) {
	t.Helper()
	previous := repo.binary
	repo.stop(t)
	repo.binary = binary
	t.Setenv("AFS_TEST_BINARY", binary)
	t.Logf("handoff %s -> %s with existing state root %s", previous, binary, repo.root)
	repo.restart(t)
}

func mutateInterchange(t *testing.T, dir, phase, linkTarget string, clean map[string][]byte) *interchangeState {
	t.Helper()
	staged := append([]byte("# staged "+phase+"\n"), 0, 255, '\n')
	working := append(bytes.Clone(staged), []byte("unstaged "+phase+"\n")...)
	untracked := append([]byte{0, 255, 128, 1}, []byte("untracked "+phase+"\n")...)
	nested := append([]byte{255, 0, 254, 0}, []byte("nested "+phase+"\n")...)
	write := func(path string, data []byte) {
		if err := os.WriteFile(filepath.Join(dir, path), data, 0o644); err != nil {
			t.Fatal(err)
		}
	}
	write("README.md", staged)
	interchangeGit(t, dir, nil, "add", "--", "README.md")
	write("README.md", working)
	write("handoff-untracked.bin", untracked)
	if err := os.MkdirAll(filepath.Join(dir, "handoff-dir", "sub"), 0o755); err != nil {
		t.Fatal(err)
	}
	write("handoff-dir/sub/content.bin", nested)
	if err := os.Remove(filepath.Join(dir, "LICENSE-MIT")); err != nil && !os.IsNotExist(err) {
		t.Fatal(err)
	}
	if err := os.Remove(filepath.Join(dir, "handoff-link")); err != nil && !os.IsNotExist(err) {
		t.Fatal(err)
	}
	if err := os.Symlink(linkTarget, filepath.Join(dir, "handoff-link")); err != nil {
		t.Fatal(err)
	}

	// The branch points to a newly created local commit, proving both the ref
	// and its unreachable-from-origin object survive the daemon handoff.
	commit := bytes.TrimSpace(interchangeGit(t, dir, nil,
		"-c", "user.name=Interchange", "-c", "user.email=interchange@example.invalid",
		"commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "handoff "+phase))
	interchangeGit(t, dir, nil, "branch", "handoff-"+phase, string(commit))
	return &interchangeState{
		StagedREADME: staged, WorkingREADME: working, UntrackedData: untracked, NestedData: nested,
		IndexEntries: interchangeGit(t, dir, nil, "ls-files", "--stage", "-z"),
		IndexTree:    interchangeGit(t, dir, nil, "write-tree"),
		HEAD:         interchangeGit(t, dir, nil, "rev-parse", "HEAD"),
		HeadRef:      interchangeGit(t, dir, nil, "symbolic-ref", "HEAD"),
		LocalRefs:    interchangeGit(t, dir, nil, "for-each-ref", "--format=%(refname)%00%(objectname)", "refs/heads/"),
		CleanFiles:   clean, SymlinkTarget: linkTarget,
	}
}

func assertInterchange(t *testing.T, repo *mountedE2ERepo, want *interchangeState) {
	t.Helper()
	read := func(path string, expected []byte) {
		got, err := os.ReadFile(filepath.Join(repo.mountPath, path))
		if err != nil {
			t.Fatalf("%s read %s: %v", repo.binary, path, err)
		}
		if !bytes.Equal(got, expected) {
			t.Fatalf("%s changed %s bytes: got %x want %x", repo.binary, path, got, expected)
		}
	}
	read("README.md", want.WorkingREADME)
	read("handoff-untracked.bin", want.UntrackedData)
	read("handoff-dir/sub/content.bin", want.NestedData)
	for path, data := range want.CleanFiles {
		read(path, data)
	}
	if _, err := os.Lstat(filepath.Join(repo.mountPath, "LICENSE-MIT")); !os.IsNotExist(err) {
		t.Fatalf("%s lost tracked tombstone: stat LICENSE-MIT = %v", repo.binary, err)
	}
	info, err := os.Lstat(filepath.Join(repo.mountPath, "handoff-link"))
	if err != nil || info.Mode()&os.ModeSymlink == 0 {
		t.Fatalf("%s lost symlink: info=%v error=%v", repo.binary, info, err)
	}
	target, err := os.Readlink(filepath.Join(repo.mountPath, "handoff-link"))
	if err != nil || target != want.SymlinkTarget {
		t.Fatalf("%s symlink target=%q error=%v, want %q", repo.binary, target, err, want.SymlinkTarget)
	}
	if target == "README.md" {
		read("handoff-link", want.WorkingREADME)
	} else {
		read("handoff-link", want.UntrackedData)
	}
	if err := checkInterchangeIndex(repo.mountPath, want.StagedREADME, want.IndexEntries, want.IndexTree); err != nil {
		t.Fatalf("%s: %v", repo.binary, err)
	}
	for _, check := range []struct {
		name string
		args []string
		want []byte
	}{
		{"HEAD commit", []string{"rev-parse", "HEAD"}, want.HEAD},
		{"HEAD reference", []string{"symbolic-ref", "HEAD"}, want.HeadRef},
		{"local branches", []string{"for-each-ref", "--format=%(refname)%00%(objectname)", "refs/heads/"}, want.LocalRefs},
	} {
		got := interchangeGit(t, repo.mountPath, nil, check.args...)
		if !bytes.Equal(got, check.want) {
			t.Fatalf("%s changed %s: got %q want %q", repo.binary, check.name, got, check.want)
		}
	}
	for _, name := range []string{"handoff-first", "handoff-second"} {
		if bytes.Contains(want.LocalRefs, []byte("refs/heads/"+name+"\x00")) {
			interchangeGit(t, repo.mountPath, nil, "cat-file", "-e", "refs/heads/"+name+"^{commit}")
		}
	}
	status := gitStatusShortMap(t, repo.mountPath)
	expectedStatus := map[string]string{
		"README.md": "MM", "LICENSE-MIT": " D", "handoff-untracked.bin": "??",
		"handoff-dir/sub/content.bin": "??", "handoff-link": "??",
	}
	if !reflect.DeepEqual(status, expectedStatus) {
		t.Fatalf("%s status=%v, want %v", repo.binary, status, expectedStatus)
	}
	// Verify semantic index state after status may refresh its stat metadata.
	if err := checkInterchangeIndex(repo.mountPath, want.StagedREADME, want.IndexEntries, want.IndexTree); err != nil {
		t.Fatal(err)
	}
	waitForCondition(t, 5*time.Second, "mounted interchange state", func() (bool, string) {
		state, details, err := selectedE2EStatus(t, repo.root, repoName)
		if err != nil {
			return false, err.Error()
		}
		if state != "mounted" || details["overlay_dirty"] != "true" || details["head"] != string(bytes.TrimSpace(want.HEAD)) {
			return false, fmt.Sprintf("state=%s details=%v", state, details)
		}
		return true, ""
	})
}

func recordInterchange(t *testing.T, journal *interchangeJournal) func(string) {
	t.Helper()
	path := ""
	if dir := os.Getenv("AFS_TEST_ARTIFACT_DIR"); dir != "" {
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatal(err)
		}
		file, err := os.CreateTemp(dir, "interchange-"+journal.Direction+"-*.json")
		if err != nil {
			t.Fatal(err)
		}
		path = file.Name()
		if err := file.Close(); err != nil {
			t.Fatal(err)
		}
		t.Logf("interchange checkpoint: %s", path)
	}
	write := func() error {
		if path == "" {
			return nil
		}
		data, err := json.MarshalIndent(journal, "", "  ")
		if err != nil {
			return err
		}
		file, err := os.CreateTemp(filepath.Dir(path), ".interchange-*.tmp")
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
		return os.Rename(file.Name(), path)
	}
	t.Cleanup(func() {
		journal.Finished, journal.Failed = true, t.Failed()
		if err := write(); err != nil {
			t.Errorf("interchange checkpoint: %v", err)
		}
		if path == "" && t.Failed() {
			t.Logf("interchange failed during %s", strings.Join(journal.Phases, " -> "))
		}
	})
	return func(phase string) {
		journal.Phases = append(journal.Phases, phase)
		if err := write(); err != nil {
			t.Fatal(err)
		}
		t.Logf("interchange %s: %s", journal.Direction, phase)
	}
}
