// Command crosswalk checks declarations and reviewed mappings, not test execution.
package main

import (
	"crypto/sha256"
	"encoding/json"
	"flag"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"unicode/utf8"
)

type reference struct {
	File   string `json:"file"`
	Symbol string `json:"symbol"`
	Kind   string `json:"kind"`
	SHA256 string `json:"sha256"`
}
type entry struct {
	Source string      `json:"source"`
	Symbol string      `json:"symbol"`
	Kind   string      `json:"kind"`
	SHA256 string      `json:"sha256"`
	Status string      `json:"status"`
	Reason string      `json:"reason"`
	Rust   []reference `json:"rust"`
}
type manifest struct {
	Version int     `json:"version"`
	Scope   string  `json:"scope"`
	Entries []entry `json:"entries"`
}
type report struct {
	Tests                   int      `json:"tests"`
	Benchmarks              int      `json:"benchmarks"`
	Mapped                  int      `json:"mapped"`
	Partial                 int      `json:"partial"`
	Unresolved              int      `json:"unresolved"`
	ConsistencyOK           bool     `json:"consistency_ok"`
	SemanticMappingComplete bool     `json:"semantic_mapping_complete"`
	Errors                  []string `json:"errors"`
	Gaps                    []entry  `json:"gaps"`
}

func main() { os.Exit(run(os.Args[1:], os.Stdout, os.Stderr)) }

func run(args []string, out, errOut io.Writer) int {
	flags := flag.NewFlagSet("crosswalk", flag.ContinueOnError)
	flags.SetOutput(errOut)
	root := flags.String("root", ".", "repository root")
	path := flags.String("manifest", "docs/migration/test-crosswalk.json", "manifest path relative to root")
	refresh := flags.Bool("refresh", false, "add new Go declarations as unresolved; preserve stale rows/hashes for review")
	strict := flags.Bool("strict", false, "fail if any mapping remains partial or unresolved")
	jsonPath := flags.String("json", "", "machine-readable report output (use - for stdout)")
	if err := flags.Parse(args); err != nil {
		return 2
	}
	if flags.NArg() != 0 {
		fmt.Fprintln(errOut, "unexpected positional arguments")
		return 2
	}
	inventory, err := goInventory(*root)
	if err != nil {
		fmt.Fprintln(errOut, err)
		return 1
	}
	manifestPath, err := repoPath(*root, *path)
	if err != nil {
		fmt.Fprintln(errOut, err)
		return 1
	}
	m := manifest{Version: 1, Scope: "internal/**/*.go Test/Benchmark declarations; all platform build tags"}
	data, err := os.ReadFile(manifestPath)
	if err == nil {
		decoder := json.NewDecoder(strings.NewReader(string(data)))
		decoder.DisallowUnknownFields()
		if err = decoder.Decode(&m); err == nil {
			var extra any
			if trailing := decoder.Decode(&extra); trailing != io.EOF {
				err = fmt.Errorf("manifest contains trailing JSON")
			}
		}
	} else if *refresh && os.IsNotExist(err) {
		err = nil
	}
	if err != nil {
		fmt.Fprintln(errOut, err)
		return 1
	}
	if *refresh {
		m = refreshManifest(m, inventory)
		if err := writeJSON(manifestPath, m); err != nil {
			fmt.Fprintln(errOut, err)
			return 1
		}
	}
	r := check(*root, m, inventory)
	if *jsonPath != "" {
		if *jsonPath == "-" {
			if err := json.NewEncoder(out).Encode(r); err != nil {
				fmt.Fprintln(errOut, err)
				return 1
			}
		} else if err := writeJSON(*jsonPath, r); err != nil {
			fmt.Fprintln(errOut, err)
			return 1
		}
	}
	summary := out
	if *jsonPath == "-" {
		summary = errOut
	}
	fmt.Fprintf(summary, "Crosswalk: %d Go tests, %d Go benchmarks; %d mapped, %d partial, %d unresolved.\n", r.Tests, r.Benchmarks, r.Mapped, r.Partial, r.Unresolved)
	fmt.Fprintf(summary, "Inventory consistency: %t. Semantic mapping complete: %t. Execution/platform parity is not assessed.\n", r.ConsistencyOK, r.SemanticMappingComplete)
	for _, problem := range r.Errors {
		fmt.Fprintln(errOut, problem)
	}
	if !r.ConsistencyOK {
		return 1
	}
	if *strict && !r.SemanticMappingComplete {
		fmt.Fprintln(errOut, "strict gate: partial/unresolved mappings remain")
		return 1
	}
	return 0
}

func writeJSON(path string, value any) error {
	data, err := json.MarshalIndent(value, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(path, append(data, '\n'), 0o644)
}
func repoPath(root, path string) (string, error) {
	if path == "" || strings.Contains(path, "\\") || !filepath.IsLocal(filepath.FromSlash(path)) {
		return "", fmt.Errorf("path must be repository-relative using slashes: %q", path)
	}
	return filepath.Join(root, filepath.FromSlash(path)), nil
}
func digest(data []byte) string {
	return fmt.Sprintf("%x", sha256.Sum256([]byte(strings.ReplaceAll(string(data), "\r\n", "\n"))))
}
func key(e entry) string { return e.Source + "::" + e.Symbol }

func goInventory(root string) ([]entry, error) {
	var result []entry
	err := filepath.WalkDir(filepath.Join(root, "internal"), func(path string, d fs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if d.IsDir() || !strings.HasSuffix(path, ".go") {
			return nil
		}
		data, err := os.ReadFile(path)
		if err != nil {
			return err
		}
		set := token.NewFileSet()
		file, err := parser.ParseFile(set, path, data, 0)
		if err != nil {
			return err
		}
		rel, err := filepath.Rel(root, path)
		if err != nil {
			return err
		}
		for _, declaration := range file.Decls {
			fn, ok := declaration.(*ast.FuncDecl)
			if !ok || fn.Recv != nil || fn.Body == nil {
				continue
			}
			kind := ""
			for _, prefix := range []string{"Test", "Benchmark"} {
				if strings.HasPrefix(fn.Name.Name, prefix) {
					kind = strings.ToLower(prefix)
					break
				}
			}
			if kind == "" {
				continue
			}
			start, end := set.Position(fn.Pos()).Offset, set.Position(fn.End()).Offset
			result = append(result, entry{Source: filepath.ToSlash(rel), Symbol: fn.Name.Name, Kind: kind, SHA256: digest(data[start:end])})
		}
		return nil
	})
	sort.Slice(result, func(i, j int) bool { return key(result[i]) < key(result[j]) })
	if err == nil && len(result) == 0 {
		err = fmt.Errorf("no internal Go Test/Benchmark declarations found")
	}
	return result, err
}

func refreshManifest(m manifest, inventory []entry) manifest {
	present := make(map[string]bool)
	for _, e := range m.Entries {
		present[key(e)] = true
	}
	for _, e := range inventory {
		if present[key(e)] {
			continue
		}
		e.Status = "unresolved"
		e.Reason = "No assertion-level Rust mapping has been reviewed for this declaration; compare every table/subtest and fixture contract before classifying it as mapped."
		e.Rust = []reference{}
		m.Entries = append(m.Entries, e)
	}
	sort.Slice(m.Entries, func(i, j int) bool { return key(m.Entries[i]) < key(m.Entries[j]) })
	return m
}

func check(root string, m manifest, inventory []entry) report {
	r := report{Errors: []string{}, Gaps: []entry{}}
	fail := func(format string, args ...any) { r.Errors = append(r.Errors, fmt.Sprintf(format, args...)) }
	if m.Version != 1 {
		fail("unsupported manifest version: %d", m.Version)
	}
	if strings.TrimSpace(m.Scope) == "" {
		fail("manifest scope is required")
	}
	actual := make(map[string]entry)
	for _, e := range inventory {
		actual[key(e)] = e
		if e.Kind == "test" {
			r.Tests++
		} else {
			r.Benchmarks++
		}
	}
	seen := make(map[string]bool)
	for _, e := range m.Entries {
		id := key(e)
		if seen[id] {
			fail("duplicate row: %s", id)
		}
		seen[id] = true
		original, found := actual[id]
		if !found {
			fail("stale row: %s no longer exists", id)
		} else {
			if e.Kind != original.Kind {
				fail("wrong declaration kind: %s", id)
			}
			if e.SHA256 != original.SHA256 {
				fail("stale source review: %s (current sha256 %s)", id, original.SHA256)
			}
		}
		if strings.TrimSpace(e.Reason) == "" {
			fail("missing semantic evidence/gap reason: %s", id)
		}
		switch e.Status {
		case "mapped":
			r.Mapped++
		case "partial":
			r.Partial++
			r.Gaps = append(r.Gaps, e)
		case "unresolved":
			r.Unresolved++
			r.Gaps = append(r.Gaps, e)
		default:
			fail("invalid status %q: %s", e.Status, id)
		}
		if (e.Status == "mapped" || e.Status == "partial") && len(e.Rust) == 0 {
			fail("%s row has no Rust references: %s", e.Status, id)
		}
		refs := make(map[string]bool)
		for _, ref := range e.Rust {
			refID := ref.File + "::" + ref.Symbol
			if refs[refID] {
				fail("duplicate Rust reference: %s -> %s", id, refID)
			}
			refs[refID] = true
			if ref.Kind != "test" && ref.Kind != "workload" {
				fail("invalid Rust reference kind: %s", refID)
				continue
			}
			if e.Kind == "test" && ref.Kind != "test" {
				fail("Go test must reference a Rust test: %s", id)
				continue
			}
			if e.Kind == "benchmark" && ref.Kind != "workload" {
				fail("Go benchmark must reference a Rust workload: %s", id)
				continue
			}
			if !strings.HasSuffix(ref.File, ".rs") || (ref.Kind == "workload" && !strings.HasPrefix(ref.File, "benches/")) {
				fail("invalid Rust reference file: %s", refID)
				continue
			}
			path, err := repoPath(root, ref.File)
			if err != nil {
				fail("%s: %v", id, err)
				continue
			}
			data, err := os.ReadFile(path)
			if err != nil {
				fail("%s: %v", id, err)
				continue
			}
			function, err := rustFunction(data, ref.Symbol, ref.Kind == "test")
			if err != nil {
				fail("%s -> %s: %v", id, refID, err)
				continue
			}
			if ref.SHA256 != digest(function) {
				fail("stale Rust review: %s -> %s (current sha256 %s)", id, refID, digest(function))
			}
		}
	}
	for id := range actual {
		if !seen[id] {
			fail("missing row: %s", id)
		}
	}
	sort.Strings(r.Errors)
	r.ConsistencyOK = len(r.Errors) == 0
	r.SemanticMappingComplete = r.ConsistencyOK && r.Partial == 0 && r.Unresolved == 0
	return r
}

var rustDeclaration = regexp.MustCompile(`\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:<[^;{}]*>)?\s*\(`)
var testAttribute = regexp.MustCompile(`(?s)#\s*\[\s*test\s*\]\s*(?:#\s*\[[^\]]*\]\s*)*(?:pub(?:\s*\([^)]*\))?\s+)?(?:async\s+)?$`)

// Lexical existence check only: deliberately does not claim cfg/platform execution.
func rustFunction(data []byte, symbol string, requireTest bool) ([]byte, error) {
	clean := maskRust(data)
	var matches [][]int
	for _, match := range rustDeclaration.FindAllSubmatchIndex(clean, -1) {
		if string(clean[match[2]:match[3]]) == symbol {
			matches = append(matches, match)
		}
	}
	if len(matches) != 1 {
		return nil, fmt.Errorf("expected one function declaration, found %d", len(matches))
	}
	match := matches[0]
	if requireTest && !testAttribute.Match(clean[:match[0]]) {
		return nil, fmt.Errorf("function lacks an adjacent #[test] attribute")
	}
	start := match[0]
	open := start
	for open < len(clean) && clean[open] != '{' && clean[open] != ';' {
		open++
	}
	if open == len(clean) || clean[open] != '{' {
		return nil, fmt.Errorf("function has no body")
	}
	depth := 1
	for end := open + 1; end < len(clean); end++ {
		switch clean[end] {
		case '{':
			depth++
		case '}':
			depth--
		}
		if depth == 0 {
			return data[start : end+1], nil
		}
	}
	return nil, fmt.Errorf("function has an unclosed body")
}

func maskRust(data []byte) []byte {
	result := append([]byte(nil), data...)
	blank := func(start, end int) {
		for j := start; j < end; j++ {
			if result[j] != '\n' && result[j] != '\r' {
				result[j] = ' '
			}
		}
	}
	for i := 0; i < len(data); {
		start, end := i, i
		switch {
		case i+1 < len(data) && string(data[i:i+2]) == "//":
			end = i + 2
			for end < len(data) && data[end] != '\n' {
				end++
			}
		case i+1 < len(data) && string(data[i:i+2]) == "/*":
			depth := 1
			end = i + 2
			for end < len(data) && depth > 0 {
				if end+1 < len(data) && string(data[end:end+2]) == "/*" {
					depth++
					end += 2
				} else if end+1 < len(data) && string(data[end:end+2]) == "*/" {
					depth--
					end += 2
				} else {
					end++
				}
			}
		case data[i] == 'r':
			quote := i + 1
			for quote < len(data) && data[quote] == '#' {
				quote++
			}
			if quote < len(data) && data[quote] == '"' {
				closing := "\"" + strings.Repeat("#", quote-i-1)
				offset := strings.Index(string(data[quote+1:]), closing)
				if offset < 0 {
					end = len(data)
				} else {
					end = quote + 1 + offset + len(closing)
				}
			}
		case data[i] == '"':
			end = i + 1
			for end < len(data) {
				if data[end] == '\\' {
					end += 2
				} else if data[end] == '"' {
					end++
					break
				} else {
					end++
				}
			}
			if end > len(data) {
				end = len(data)
			}
		case data[i] == '\'':
			_, width := utf8.DecodeRune(data[i+1:])
			next := i + 1 + width
			if i+1 < len(data) && data[i+1] == '\\' {
				next = i + 2
				for next < len(data) && data[next] != '\'' && data[next] != '\n' {
					next++
				}
				if next == i+2 && next+1 < len(data) && data[next+1] == '\'' {
					next++
				}
			}
			if next < len(data) && data[next] == '\'' {
				end = next + 1
			}
		}
		if end > start {
			blank(start, end)
			i = end
		} else {
			i++
		}
	}
	return result
}
