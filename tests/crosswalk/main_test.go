package main

import (
	"bytes"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func fixture(t *testing.T) (string, manifest, []entry) {
	t.Helper()
	root := t.TempDir()
	for path, text := range map[string]string{
		"internal/example/example_test.go": "//go:build linux\n\npackage example\nfunc TestExample(t *testing.T) { check(1) }\nfunc BenchmarkExample(b *testing.B) { check(2) }\nfunc (x helper) TestMethod() {}\n",
		"src/example.rs":                   "#[cfg(test)]\nmod tests {\n#[test]\nfn equivalent() { assert_eq!(1, 1); }\n}\n",
	} {
		full := filepath.Join(root, filepath.FromSlash(path))
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(text), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	items, err := goInventory(root)
	if err != nil {
		t.Fatal(err)
	}
	if len(items) != 2 {
		t.Fatalf("inventory: %+v", items)
	}
	m := refreshManifest(manifest{Version: 1, Scope: "internal Go declarations"}, items)
	return root, m, items
}

func TestConsistencyRejectsMissingStaleDuplicateAndChangedSource(t *testing.T) {
	for name, mutate := range map[string]func(*manifest){
		"missing row":         func(m *manifest) { m.Entries = m.Entries[:1] },
		"stale row":           func(m *manifest) { m.Entries[0].Symbol = "BenchmarkRemoved" },
		"duplicate row":       func(m *manifest) { m.Entries = append(m.Entries, m.Entries[0]) },
		"stale source review": func(m *manifest) { m.Entries[0].SHA256 = "old" },
	} {
		t.Run(name, func(t *testing.T) {
			root, m, items := fixture(t)
			mutate(&m)
			r := check(root, m, items)
			if r.ConsistencyOK || !strings.Contains(strings.Join(r.Errors, "\n"), name) {
				t.Fatalf("report: %+v", r)
			}
		})
	}
}

func TestRustReferencesRequireExistingTestAndReviewedBody(t *testing.T) {
	for name, ref := range map[string]reference{
		"missing function":   {File: "src/example.rs", Symbol: "missing", Kind: "test"},
		"changed assertions": {File: "src/example.rs", Symbol: "equivalent", Kind: "test", SHA256: "old"},
		"path escape":        {File: "../outside.rs", Symbol: "equivalent", Kind: "test"},
		"wrong kind":         {File: "src/example.rs", Symbol: "equivalent", Kind: "workload"},
	} {
		t.Run(name, func(t *testing.T) {
			root, m, items := fixture(t)
			m.Entries[1].Status = "mapped"
			m.Entries[1].Rust = []reference{ref}
			if r := check(root, m, items); r.ConsistencyOK {
				t.Fatalf("invalid reference accepted: %+v", r)
			}
		})
	}
	root, m, items := fixture(t)
	data, err := os.ReadFile(filepath.Join(root, "src/example.rs"))
	if err != nil {
		t.Fatal(err)
	}
	body, err := rustFunction(data, "equivalent", true)
	if err != nil {
		t.Fatal(err)
	}
	m.Entries[1].Status = "mapped"
	m.Entries[1].Rust = []reference{{File: "src/example.rs", Symbol: "equivalent", Kind: "test", SHA256: digest(body)}}
	if r := check(root, m, items); !r.ConsistencyOK || r.Mapped != 1 || r.SemanticMappingComplete {
		t.Fatalf("report: %+v", r)
	}
}

func TestRustScannerIgnoresCommentsAndLiteralsAndRequiresTestAttribute(t *testing.T) {
	data := []byte(`// #[test] fn example() {}
/* nested /* fn example() {} */ comment */
const DOC: &str = r###"#[test] fn example() {}"###;
#[test]
#[cfg(unix)]
fn example() { let quote = '\''; let brace = '}'; let s = "}"; let raw = r#"{"#; assert!(true); }
fn helper<'a>(x: &'a str) {}`)
	body, err := rustFunction(data, "example", true)
	if err != nil || !strings.HasSuffix(string(body), "assert!(true); }") {
		t.Fatalf("body=%q error=%v", body, err)
	}
	if _, err := rustFunction(data, "helper", true); err == nil {
		t.Fatal("ordinary helper accepted as test")
	}
	if _, err := rustFunction([]byte("#[test] fn example() {} #[test] fn example() {}"), "example", true); err == nil {
		t.Fatal("ambiguous name accepted")
	}
}

func TestRefreshPreservesStaleHashesAndRemovedRows(t *testing.T) {
	_, m, items := fixture(t)
	m.Entries[0].SHA256 = "reviewed-old-body"
	m.Entries[0].Symbol = "BenchmarkRemoved"
	updated := refreshManifest(m, items)
	if len(updated.Entries) != 3 {
		t.Fatalf("refresh removed stale row: %+v", updated)
	}
	for _, e := range updated.Entries {
		if e.Symbol == "BenchmarkRemoved" && e.SHA256 != "reviewed-old-body" {
			t.Fatal("refresh silently updated reviewed hash")
		}
		if e.Symbol == "BenchmarkExample" && e.Status != "unresolved" {
			t.Fatal("new row was automatically certified")
		}
	}
}

func TestStrictGateRejectsGapsWhileJSONReportsConsistency(t *testing.T) {
	root, m, _ := fixture(t)
	if err := writeJSON(filepath.Join(root, "manifest.json"), m); err != nil {
		t.Fatal(err)
	}
	var out, diagnostics bytes.Buffer
	if code := run([]string{"-root", root, "-manifest", "manifest.json", "-json", "-"}, &out, &diagnostics); code != 0 {
		t.Fatalf("code %d: %s", code, diagnostics.String())
	}
	var result report
	if err := json.Unmarshal(out.Bytes(), &result); err != nil {
		t.Fatal(err)
	}
	if !result.ConsistencyOK || result.SemanticMappingComplete || len(result.Gaps) != 2 {
		t.Fatalf("report: %+v", result)
	}
	out.Reset()
	diagnostics.Reset()
	if code := run([]string{"-root", root, "-manifest", "manifest.json", "-strict"}, &out, &diagnostics); code == 0 {
		t.Fatal("strict gate accepted unresolved cases")
	}
}
