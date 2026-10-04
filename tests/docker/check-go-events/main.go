// check-go-events rejects incomplete or skipped required mounted test runs.
package main

import (
	"bufio"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"regexp"
	"slices"
	"strings"
)

func main() {
	listPath := flag.String("list", "", "go test -list output containing required tests")
	eventsPath := flag.String("events", "", "go test -json event file to validate")
	patternOnly := flag.Bool("pattern", false, "print exact selection regex for the discovered inventory")
	flag.Parse()
	if err := run(*listPath, *eventsPath, *patternOnly); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run(listPath, eventsPath string, patternOnly bool) error {
	list, err := os.Open(listPath)
	if err != nil {
		return err
	}
	defer list.Close()
	expected, err := readInventory(list)
	if err != nil {
		return err
	}
	if patternOnly {
		fmt.Printf("^(%s)$\n", strings.Join(expected, "|"))
		return nil
	}
	events, err := os.Open(eventsPath)
	if err != nil {
		return err
	}
	defer events.Close()
	if err := checkEvents(events, expected, os.Stdout); err != nil {
		return err
	}
	fmt.Printf("verified %d required top-level tests and all reported subtests; no skips\n", len(expected))
	return nil
}

func readInventory(r io.Reader) ([]string, error) {
	var names []string
	seen := make(map[string]bool)
	valid := regexp.MustCompile(`^Test[A-Za-z0-9_]+$`)
	scanner := bufio.NewScanner(r)
	for scanner.Scan() {
		name := strings.TrimSpace(scanner.Text())
		// This is the only opt-in benchmark test excluded from mounted
		// acceptance. All other discovered TestE2E names are mandatory.
		if name == "TestE2EBenchmarkRepos" || !valid.MatchString(name) {
			continue
		}
		if seen[name] {
			return nil, fmt.Errorf("duplicate required test %s", name)
		}
		seen[name] = true
		names = append(names, name)
	}
	if err := scanner.Err(); err != nil {
		return nil, err
	}
	if len(names) == 0 {
		return nil, errors.New("no required tests discovered")
	}
	return names, nil
}

type testEvent struct {
	Action  string
	Package string
	Test    string
	Output  string
}

func checkEvents(r io.Reader, expected []string, output io.Writer) error {
	if output == nil {
		output = io.Discard
	}
	if len(expected) == 0 {
		return errors.New("no required tests supplied")
	}
	status := make(map[string]string)
	packages := make(map[string]string)
	var failures []error
	decoder := json.NewDecoder(r)
	for {
		var event testEvent
		if err := decoder.Decode(&event); err != nil {
			if errors.Is(err, io.EOF) {
				break
			}
			return fmt.Errorf("decode Go test event: %w", err)
		}
		if _, err := io.WriteString(output, event.Output); err != nil {
			return err
		}
		if event.Test == "" {
			switch event.Action {
			case "start", "pass", "fail", "skip":
				packages[event.Package] = event.Action
				if event.Action == "fail" {
					failures = append(failures, fmt.Errorf("package %s failed", event.Package))
				} else if event.Action == "skip" {
					failures = append(failures, fmt.Errorf("package %s skipped", event.Package))
				}
			}
			continue
		}
		if event.Action != "run" && event.Action != "pass" && event.Action != "fail" && event.Action != "skip" {
			continue
		}
		parent, _, _ := strings.Cut(event.Test, "/")
		if !slices.Contains(expected, parent) {
			failures = append(failures, fmt.Errorf("unexpected test %s", event.Test))
		}
		previous := status[event.Test]
		if event.Action == "run" {
			if previous != "" {
				failures = append(failures, fmt.Errorf("%s ran more than once", event.Test))
			}
		} else if previous != "run" {
			failures = append(failures, fmt.Errorf("%s has %s event without a matching run", event.Test, event.Action))
		}
		status[event.Test] = event.Action
		switch event.Action {
		case "fail":
			failures = append(failures, fmt.Errorf("%s failed", event.Test))
		case "skip":
			failures = append(failures, fmt.Errorf("%s skipped", event.Test))
		}
	}
	for _, name := range expected {
		if status[name] == "" {
			failures = append(failures, fmt.Errorf("%s did not run", name))
		}
	}
	for name, action := range status {
		if action == "run" {
			failures = append(failures, fmt.Errorf("%s has no terminal event", name))
		}
	}
	if len(packages) != 1 {
		failures = append(failures, fmt.Errorf("got %d packages, want exactly one required package", len(packages)))
	}
	for name, action := range packages {
		if action != "pass" {
			failures = append(failures, fmt.Errorf("package %s has no passing terminal event", name))
		}
	}
	return errors.Join(failures...)
}
