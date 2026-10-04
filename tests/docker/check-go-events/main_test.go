package main

import (
	"strings"
	"testing"
)

func TestRequiredEvents(t *testing.T) {
	const start = `{"Action":"start","Package":"example"}` + "\n"
	const run = `{"Action":"run","Package":"example","Test":"TestRequired"}` + "\n"
	const pass = `{"Action":"pass","Package":"example","Test":"TestRequired"}` + "\n"
	const done = `{"Action":"pass","Package":"example"}` + "\n"
	for _, tc := range []struct {
		name      string
		events    string
		wantError string
	}{
		{"complete", start + run + pass + done, ""},
		{"missing required test", start + done, "TestRequired did not run"},
		{"zero events", "", "TestRequired did not run"},
		{"top level skip", start + run + `{"Action":"skip","Package":"example","Test":"TestRequired"}` + "\n" + done, "TestRequired skipped"},
		{"nested skip", start + run + `{"Action":"run","Package":"example","Test":"TestRequired/child"}` + "\n" + `{"Action":"skip","Package":"example","Test":"TestRequired/child"}` + "\n" + pass + done, "TestRequired/child skipped"},
		{"unfinished nested test", start + run + `{"Action":"run","Package":"example","Test":"TestRequired/child"}` + "\n" + pass + done, "TestRequired/child has no terminal event"},
		{"unfinished parent", start + run + done, "TestRequired has no terminal event"},
		{"unexpected test", start + run + pass + `{"Action":"run","Package":"example","Test":"TestOther"}` + "\n" + done, "unexpected test TestOther"},
		{"duplicate execution", start + run + pass + run + pass + done, "TestRequired ran more than once"},
		{"test failure", start + run + `{"Action":"fail","Package":"example","Test":"TestRequired"}` + "\n" + done, "TestRequired failed"},
		{"package failure", start + run + pass + `{"Action":"fail","Package":"example"}` + "\n", "package example failed"},
		{"truncated package", start + run + pass, "package example has no passing terminal event"},
		{"invalid JSON", "not JSON\n", "decode Go test event"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			err := checkEvents(strings.NewReader(tc.events), []string{"TestRequired"}, nil)
			if tc.wantError == "" {
				if err != nil {
					t.Fatal(err)
				}
			} else if err == nil || !strings.Contains(err.Error(), tc.wantError) {
				t.Fatalf("error = %v, want containing %q", err, tc.wantError)
			}
		})
	}
}

func TestInventory(t *testing.T) {
	names, err := readInventory(strings.NewReader("TestE2E\nTestE2ESelectedBinaryCleanup\nTestE2EBenchmarkRepos\nok example 0.1s\n"))
	if err != nil {
		t.Fatal(err)
	}
	if got := strings.Join(names, ","); got != "TestE2E,TestE2ESelectedBinaryCleanup" {
		t.Fatalf("inventory = %q", got)
	}
	for _, input := range []string{"", "TestE2EBenchmarkRepos\n", "TestE2E\nTestE2E\n"} {
		if _, err := readInventory(strings.NewReader(input)); err == nil {
			t.Fatalf("invalid inventory %q accepted", input)
		}
	}
}
