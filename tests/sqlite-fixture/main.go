// Test-only bridge used by tests/sqlite_compatibility.rs. It deliberately uses
// the Go stores, not duplicated SQL, to exchange persisted state with Rust.
package main

import (
	"context"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	"github.com/cloudflare/artifact-fs/internal/model"
	"github.com/cloudflare/artifact-fs/internal/overlay"
	"github.com/cloudflare/artifact-fs/internal/registry"
	"github.com/cloudflare/artifact-fs/internal/snapshot"
)

var ctx = context.Background()

const stamp int64 = 1600000000123456789
const rawFile = "dir/file-\xff\t\n"
const renamedFile = "dir/renamed-\xfe"

func must(err error) {
	if err != nil {
		panic(err)
	}
}
func take[T any](v T, err error) T { must(err); return v }
func hx(s string) string           { return hex.EncodeToString([]byte(s)) }

func config(root string) model.RepoConfig {
	component := "state"
	if runtime.GOOS != "windows" {
		component = "state-\xff"
	}
	data := filepath.Join(root, component)
	return model.RepoConfig{
		ID: "sqlite-fixture-id", Name: "sqlite-fixture", MountRoot: filepath.Join(data, "mounts"),
		MountPath: filepath.Join(data, "mounts", "repo"), RemoteURL: "https://example.invalid/repo.git",
		RemoteURLRedacted: "https://example.invalid/repo.git", Branch: "fixture",
		RefreshInterval: time.Duration(1234567890), GitDir: filepath.Join(data, "repo.git"),
		OverlayDir: filepath.Join(data, "overlay"), BlobCacheDir: filepath.Join(data, "blobs"),
		MetaDBPath: filepath.Join(data, "snapshot.db"), OverlayDBPath: filepath.Join(data, "overlay.db"),
		Enabled: true, FetchRef: "refs/tags/fixture", PrepareState: "failed", PrepareError: "fixture interrupted",
		RequiredCommit: strings.Repeat("a", 40), HistoryDepth: 7, RemoteRefreshDisabled: true,
		AcquiredRef: "refs/tags/fixture", AcquiredCommit: strings.Repeat("a", 40),
		AcquiredAt: time.Unix(0, stamp), ConfigVersion: "fixture-v1",
	}
}

func nodes() []model.BaseNode {
	return []model.BaseNode{
		{Path: ".", Type: "dir", Mode: 0o040755, ObjectOID: strings.Repeat("c", 40), SizeState: "known"},
		{Path: "dir", Type: "dir", Mode: 0o040750, ObjectOID: strings.Repeat("d", 40), SizeState: "known"},
		{Path: rawFile, Type: "file", Mode: 0o100755, ObjectOID: strings.Repeat("e", 40), SizeState: "known", SizeBytes: 12},
		{Path: "later", Type: "file", Mode: 0o100644, ObjectOID: strings.Repeat("f", 40), SizeState: "unknown"},
		{Path: "link", Type: "symlink", Mode: 0o120000, ObjectOID: strings.Repeat("b", 40), SizeState: "known", SizeBytes: 11},
	}
}

func create(root string) {
	cfg := config(root)
	r := take(registry.New(ctx, filepath.Join(root, "registry.db")))
	defer r.Close()
	must(r.AddRepo(ctx, cfg))
	s := take(snapshot.New(ctx, cfg.MetaDBPath))
	defer s.Close()
	if take(s.PublishGeneration(ctx, cfg.RequiredCommit, "refs/heads/fixture", nodes())) != 1 {
		panic("initial generation")
	}
	o := take(overlay.New(ctx, cfg))
	defer o.Close()
	must(o.Mkdir(ctx, "dir", 0o750))
	take(o.CreateFile(ctx, rawFile, 0o640))
	take(o.WriteFile(ctx, rawFile, 0, []byte{0, 255, 'i', 'n', 'i', 't', '\r', '\n'}))
	must(o.SetMtime(ctx, rawFile, time.Unix(0, stamp)))
	take(o.CreateSymlink(ctx, "link", "../raw-\xfe/target"))
	must(o.Remove(ctx, "deleted-\xff"))
	sourcePath := filepath.Join(root, "copy-source")
	must(os.WriteFile(sourcePath, []byte{0, 254, 'b', 'a', 's', 'e'}, 0o600))
	source := take(os.Open(sourcePath))
	defer source.Close()
	base := model.BaseNode{RepoID: cfg.ID, Path: "tracked", Type: "file", Mode: 0o100755,
		ObjectOID: strings.Repeat("e", 40), SizeState: "known", SizeBytes: 6}
	take(o.EnsureCopyOnWriteFrom(ctx, cfg, "tracked", base, source))
}

func mutate(root string) {
	r := take(registry.New(ctx, filepath.Join(root, "registry.db")))
	defer r.Close()
	cfg := take(r.GetRepo(ctx, "sqlite-fixture"))
	must(r.UpdateRefresh(ctx, cfg.ID, time.Duration(5000000777), false))
	must(r.BeginPrepare(ctx, cfg, "preparing", "fixture-v2"))
	cfg = take(r.GetRepo(ctx, cfg.Name))
	must(r.UpdatePrepareStateForConfig(ctx, cfg, "ready", ""))
	must(r.RecordAcquisition(ctx, cfg, model.PreparedSource{Ref: cfg.FetchRef, Commit: cfg.RequiredCommit, Verified: true, Acquired: true}))
	s := take(snapshot.New(ctx, cfg.MetaDBPath))
	defer s.Close()
	must(s.UpdateSizes(ctx, 1, map[string]int64{strings.Repeat("f", 40): 987}))
	updated := nodes()
	updated[2].Mode = 0o100644
	if take(s.PublishGeneration(ctx, strings.Repeat("b", 40), "refs/heads/next", updated)) != 2 {
		panic("second generation")
	}
	o := take(overlay.New(ctx, cfg))
	defer o.Close()
	must(o.Rename(ctx, rawFile, renamedFile))
	must(o.Truncate(ctx, renamedFile, 0))
	take(o.WriteFile(ctx, renamedFile, 0, []byte{255, 0, 'a', 'f', 't', 'e', 'r'}))
	must(o.SetMode(ctx, renamedFile, 0o755))
	must(o.SetMtime(ctx, renamedFile, time.Unix(0, stamp+123)))
	must(o.Remove(ctx, "tracked"))
}

func configReport(c model.RepoConfig) map[string]any {
	return map[string]any{
		"id": c.ID, "name": c.Name, "mount_root": hx(c.MountRoot), "mount_path": hx(c.MountPath),
		"remote_url": c.RemoteURL, "remote_url_redacted": c.RemoteURLRedacted, "branch": c.Branch,
		"refresh_interval_ns": int64(c.RefreshInterval), "git_dir": hx(c.GitDir), "overlay_dir": hx(c.OverlayDir),
		"blob_cache_dir": hx(c.BlobCacheDir), "meta_db_path": hx(c.MetaDBPath), "overlay_db_path": hx(c.OverlayDBPath),
		"enabled": c.Enabled, "prepared_git_dir": c.PreparedGitDir, "fetch_ref": c.FetchRef,
		"prepare_state": c.PrepareState, "prepare_error": c.PrepareError, "required_commit": c.RequiredCommit,
		"history_depth": c.HistoryDepth, "remote_refresh_disabled": c.RemoteRefreshDisabled,
		"acquired_ref": c.AcquiredRef, "acquired_commit": c.AcquiredCommit, "acquired_at_ns": c.AcquiredAt.UnixNano(),
		"config_version": c.ConfigVersion,
	}
}

func nodeReport(n model.BaseNode) map[string]any {
	return map[string]any{"repo_id": n.RepoID, "path": hx(n.Path), "type": n.Type,
		"mode": n.Mode, "oid": n.ObjectOID, "size_state": n.SizeState, "size_bytes": n.SizeBytes}
}

func inspect(root string) map[string]any {
	r := take(registry.New(ctx, filepath.Join(root, "registry.db")))
	defer r.Close()
	cfg := take(r.GetRepo(ctx, "sqlite-fixture"))
	if len(take(r.ListRepos(ctx))) != 1 {
		panic("registry row count")
	}
	s := take(snapshot.New(ctx, cfg.MetaDBPath))
	defer s.Close()
	head, ref, generation, err := s.ReadState(ctx)
	must(err)
	if take(s.CurrentGeneration(ctx)) != generation {
		panic("generation disagreement")
	}
	generations := []any{}
	for g := int64(1); g <= generation; g++ {
		rows := []any{}
		for _, expected := range nodes() {
			n, found, err := s.LookupNode(ctx, g, expected.Path)
			must(err)
			if !found {
				panic(fmt.Sprintf("missing generation %d path %q", g, expected.Path))
			}
			rows = append(rows, nodeReport(n))
		}
		children := []any{}
		for _, n := range take(s.ListChildren(g, "dir")) {
			children = append(children, nodeReport(n))
		}
		generations = append(generations, map[string]any{"nodes": rows, "children": children})
	}
	o := take(overlay.New(ctx, cfg))
	defer o.Close()
	entries := []any{}
	for _, e := range take(o.ListAll(ctx)) {
		lookup, found, err := o.Lookup(ctx, e.Path)
		must(err)
		if !found || lookup != e {
			panic("overlay lookup disagrees with list")
		}
		content := ""
		if e.BackingPath != "" && e.Kind != model.OverlayKindMkdir {
			content = hex.EncodeToString(take(os.ReadFile(e.BackingPath)))
		}
		entries = append(entries, map[string]any{"repo_id": e.RepoID, "path": hx(e.Path), "kind": e.Kind,
			"backing_path": hx(e.BackingPath), "mode": e.Mode, "size_bytes": e.SizeBytes,
			"mtime_ns": e.MtimeUnixNs, "ctime_ns": e.CtimeUnixNs, "source_oid": e.SourceOID,
			"source_mode": e.SourceMode, "target": hx(e.TargetPath), "content": content})
	}
	return map[string]any{"config": configReport(cfg), "head": head, "ref": ref, "generation": generation,
		"generations": generations, "overlay": entries, "dirty_count": take(o.DirtyCount(ctx))}
}

func main() {
	if len(os.Args) != 3 {
		panic("usage: sqlite-fixture create|mutate|inspect TEMP_ROOT")
	}
	action, root := os.Args[1], os.Args[2]
	switch action {
	case "create":
		create(root)
	case "mutate":
		mutate(root)
	case "inspect":
	default:
		panic("unknown fixture action")
	}
	must(json.NewEncoder(os.Stdout).Encode(inspect(root)))
}
