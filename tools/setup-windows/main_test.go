package main

import (
	"archive/zip"
	"bytes"
	"os"
	"path/filepath"
	"testing"
)

func zipOf(t *testing.T, files map[string]string) []byte {
	var buf bytes.Buffer
	w := zip.NewWriter(&buf)
	for name, body := range files {
		f, err := w.Create(name)
		if err != nil {
			t.Fatal(err)
		}
		f.Write([]byte(body))
	}
	w.Close()
	return buf.Bytes()
}

func TestUnzipKeepsSavedAnswersAndLineEndings(t *testing.T) {
	dir := t.TempDir()
	os.MkdirAll(filepath.Join(dir, "deploy", "generated"), 0o755)
	os.WriteFile(filepath.Join(dir, "deploy", "generated", "settings.env"), []byte("mine"), 0o600)
	data := zipOf(t, map[string]string{
		"V90-main/setup.sh":                      "#!/usr/bin/env bash\necho hi\n",
		"V90-main/deploy/compose.yaml":           "services: {}\n",
		"V90-main/deploy/generated/settings.env": "theirs",
	})
	n, err := unzipInto(data, dir)
	if err != nil || n != 2 {
		t.Fatalf("n=%d err=%v", n, err)
	}
	got, _ := os.ReadFile(filepath.Join(dir, "setup.sh"))
	if string(got) != "#!/usr/bin/env bash\necho hi\n" {
		t.Fatalf("setup.sh changed: %q", got)
	}
	kept, _ := os.ReadFile(filepath.Join(dir, "deploy", "generated", "settings.env"))
	if string(kept) != "mine" {
		t.Fatalf("saved answers overwritten: %q", kept)
	}
}

func TestUnzipRefusesSomethingElse(t *testing.T) {
	if _, err := unzipInto(zipOf(t, map[string]string{"x/readme": "a"}), t.TempDir()); err == nil {
		t.Fatal("took a zip with no setup.sh")
	}
	bad := zipOf(t, map[string]string{"x/setup.sh": "a", "x/../../evil": "b"})
	if _, err := unzipInto(bad, t.TempDir()); err == nil {
		t.Fatal("wrote outside the folder")
	}
}

func TestEnginePath(t *testing.T) {
	for in, want := range map[string]string{
		`C:\Users\Bob\V90AnswererSoftModem`: "/run/desktop/mnt/host/c/Users/Bob/V90AnswererSoftModem",
		`D:\v90`:                            "/run/desktop/mnt/host/d/v90",
	} {
		got, err := enginePath(in)
		if err != nil || got != want {
			t.Errorf("%s: got %q %v, want %q", in, got, err, want)
		}
	}
	if _, err := enginePath(`\\server\share\v90`); err == nil {
		t.Error("took a network share")
	}
}

func TestVirtualAdaptersAreSkipped(t *testing.T) {
	for _, n := range []string{"vEthernet (WSL (Hyper-V firewall))", "vEthernet (Default Switch)", "docker0", "VirtualBox Host-Only Network", "Tailscale"} {
		if !virtualAdapter(n) {
			t.Errorf("%s taken for the LAN", n)
		}
	}
	for _, n := range []string{"Ethernet", "Wi-Fi", "Ethernet 2"} {
		if virtualAdapter(n) {
			t.Errorf("%s skipped", n)
		}
	}
}

func TestFaxOnlyServerIsSeenAndTurned(t *testing.T) {
	dir := t.TempDir()
	if faxOnly(dir) {
		t.Fatal("a new folder is no fax server")
	}
	os.MkdirAll(filepath.Dir(settingsFile(dir)), 0o755)
	for _, mode := range []string{"both", "modem"} {
		os.WriteFile(settingsFile(dir), []byte("SIP_PORT=5060\nLINE_MODE="+mode+"\n"), 0o600)
		if faxOnly(dir) {
			t.Fatalf("%s taken for faxes only", mode)
		}
	}
	os.WriteFile(settingsFile(dir), []byte("SIP_PORT=5060\nLINE_MODE=fax\nFAX=y\n"), 0o600)
	if !faxOnly(dir) {
		t.Fatal("fax server not seen")
	}
	if err := faxToModem(dir); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(settingsFile(dir)); string(b) != "SIP_PORT=5060\nLINE_MODE=modem\nFAX=y\n" {
		t.Fatalf("settings now %q", b)
	}
}
