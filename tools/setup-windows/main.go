// setup.exe: the V.90 modem server's installer for Windows.
//
// The server is Linux containers (Asterisk, the pacer, the modem and fax
// answerers) on host networking, and setup.sh is what configures and starts
// them. On Windows that means Docker Desktop, with host networking turned on,
// and setup.sh run inside a small Linux helper container that drives Docker
// Desktop's engine. This program:
//
//  1. checks that Docker Desktop is installed and running (starting it if it
//     is installed but not running), with Linux containers;
//
//  2. checks that host networking reaches Windows (Docker Desktop 4.34+,
//     Settings > Resources > Network > Enable host networking);
//
//  3. downloads the code into a folder, or updates the copy there, keeping
//     the answers setup.sh saved (deploy\generated);
//
//  4. finds this PC's LAN address, which setup.sh cannot see from inside
//     Docker Desktop's VM;
//
//  5. runs setup.sh in the helper container, with the folder mounted at the
//     path Docker Desktop's engine knows it by, so that the paths setup.sh
//     and Docker Compose write are ones the engine can find.
//
//     setup.exe                     set up, or update and set up again
//     setup.exe status|logs|restart|stop|uninstall
//     the same commands as ./setup.sh
//     setup.exe --dir D:\v90 ...    another folder (default: %USERPROFILE%\V90AnswererSoftModem)
//     setup.exe --branch NAME ...   a branch or tag other than main
//     setup.exe --no-update ...     use the copy that is there as it is
//     setup.exe --dry-run ...       say what would be run, and run nothing
package main

import (
	"archive/zip"
	"bufio"
	"bytes"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"time"
)

const (
	repo       = "https://github.com/ooper1234/V90AnswererSoftModem"
	helperTag  = "v90-setup-helper:1"
	probePort  = 39871
	dockerExe  = `C:\Program Files\Docker\Docker\Docker Desktop.exe`
	keepFolder = "deploy/generated"
)

// The helper: Docker's own CLI image (with Compose), and what setup.sh
// uses besides.
const helperDockerfile = `FROM docker:27.5.1-cli
RUN apk add --no-cache bash python3 curl iproute2 coreutils gawk grep sed tar \
 && (docker compose version >/dev/null 2>&1 || apk add --no-cache docker-cli-compose)
`

var (
	dryRun bool
	paused = true
	// This program's own file name, as the person who ran it knows it
	// (a Release may call it Windows_Install.exe).
	self = filepath.Base(os.Args[0])
)

func usage() {
	w := flag.CommandLine.Output()
	fmt.Fprintf(w, "Usage: %s [options] [command]\n\n", self)
	fmt.Fprintf(w, "With no command: download or update the V.90 modem server and run its setup.\n")
	fmt.Fprintf(w, "Commands (the same as ./setup.sh): status, logs, restart, stop, uninstall\n\n")
	fmt.Fprintf(w, "Options:\n")
	flag.PrintDefaults()
}

func main() {
	home, _ := os.UserHomeDir()
	dir := flag.String("dir", filepath.Join(home, "V90AnswererSoftModem"), "folder for the server")
	branch := flag.String("branch", "main", "branch or tag to download")
	noUpdate := flag.Bool("no-update", false, "use the copy in the folder as it is")
	flag.BoolVar(&dryRun, "dry-run", false, "say what would be run, and run nothing")
	noPause := flag.Bool("no-pause", false, "do not wait for Enter before closing")
	flag.Usage = usage
	flag.Parse()
	paused = !*noPause
	args := flag.Args()

	title("V.90 modem server setup for Windows")
	err := run(*dir, *branch, *noUpdate, args)
	if err != nil {
		fmt.Println()
		fail(err.Error())
		finish(1)
	}
	finish(0)
}

func run(dir, branch string, noUpdate bool, args []string) error {
	if runtime.GOOS != "windows" && !dryRun {
		return errors.New("this is the Windows installer; on Linux use install.sh")
	}
	dir, err := filepath.Abs(dir)
	if err != nil {
		return err
	}
	setupOnly := len(args) == 0

	step("Docker Desktop")
	if err := ensureDocker(); err != nil {
		return err
	}
	if setupOnly {
		if err := checkHostNetworking(); err != nil {
			return err
		}
	}

	step("The server's code")
	switch {
	case noUpdate || !setupOnly:
		if _, err := os.Stat(filepath.Join(dir, "setup.sh")); err != nil {
			if !setupOnly {
				return fmt.Errorf("%s is not set up yet; run %s with nothing after it first", dir, self)
			}
			return fmt.Errorf("there is no setup.sh in %s", dir)
		}
		info("Using " + dir)
	default:
		if err := fetchCode(dir, branch); err != nil {
			return err
		}
	}

	step("This PC on the network")
	lanIP, lanNet := lanAddress()
	if lanIP == "" {
		warn("Could not find this PC's LAN address; setup will ask for it.")
	} else {
		info(fmt.Sprintf("LAN address %s (network %s)", lanIP, lanNet))
	}

	step("Setup helper")
	if err := buildHelper(); err != nil {
		return err
	}

	step("Running setup.sh")
	if setupOnly {
		info("Windows Firewall may ask about Docker Desktop: allow it on private networks,")
		info("so the ATA and SIP provider can reach the server.")
	}
	return runSetup(dir, lanIP, lanNet, args)
}

// --- Docker Desktop ---------------------------------------------------------

func ensureDocker() error {
	if _, err := exec.LookPath("docker"); err != nil && !dryRun {
		warn("Docker Desktop is not installed.")
		info("It runs the server's Linux containers. Get it from")
		info("  https://www.docker.com/products/docker-desktop/")
		if _, err := exec.LookPath("winget"); err == nil && askYes("Install it now with winget?", true) {
			if err := command("winget", "install", "-e", "--id", "Docker.DockerDesktop",
				"--accept-package-agreements", "--accept-source-agreements"); err != nil {
				return fmt.Errorf("winget could not install Docker Desktop: %v", err)
			}
			info("Docker Desktop is installed. Start it (and sign out and in again if")
			info("Windows asks you to), turn on host networking, then run " + self + " again.")
			return fmt.Errorf("run %s again once Docker Desktop has started", self)
		}
		return fmt.Errorf("install Docker Desktop, then run %s again", self)
	}
	if dryRun {
		info("(dry run) would check: docker info")
		return nil
	}
	if !dockerUp() {
		if _, err := os.Stat(dockerExe); err == nil {
			info("Starting Docker Desktop...")
			_ = exec.Command(dockerExe).Start()
		} else {
			info("Docker is not running. Start Docker Desktop.")
		}
		info("Waiting for Docker to be ready (up to 3 minutes)...")
		deadline := time.Now().Add(3 * time.Minute)
		for !dockerUp() {
			if time.Now().After(deadline) {
				return fmt.Errorf("Docker did not start; open Docker Desktop, wait until it says it is running, then run %s again", self)
			}
			time.Sleep(3 * time.Second)
		}
	}
	out, _ := exec.Command("docker", "info", "--format", "{{.OSType}}").Output()
	if strings.TrimSpace(string(out)) != "linux" {
		return fmt.Errorf("Docker Desktop is set to Windows containers; right-click its tray icon, choose \"Switch to Linux containers...\", then run %s again", self)
	}
	if exec.Command("docker", "compose", "version").Run() != nil {
		return fmt.Errorf("Docker Compose is missing; update Docker Desktop, then run %s again", self)
	}
	ok("Docker Desktop is running")
	return nil
}

func dockerUp() bool {
	return exec.Command("docker", "info").Run() == nil
}

// Host networking: a container on the host network listens, and this PC
// connects to it at 127.0.0.1. Without Docker Desktop's host networking
// the port is only the VM's, and nothing answers.
func checkHostNetworking() error {
	if dryRun {
		info(fmt.Sprintf("(dry run) would check host networking with a listener on port %d", probePort))
		return nil
	}
	name := fmt.Sprintf("v90-netcheck-%d", os.Getpid())
	start := exec.Command("docker", "run", "-d", "--rm", "--name", name, "--network", "host",
		"busybox:1.36.1", "sh", "-c", fmt.Sprintf("echo ok | nc -l -p %d", probePort))
	if out, err := start.CombinedOutput(); err != nil {
		return fmt.Errorf("could not start a test container: %v\n%s", err, out)
	}
	defer exec.Command("docker", "rm", "-f", name).Run()
	reached := false
	for i := 0; i < 20 && !reached; i++ {
		time.Sleep(500 * time.Millisecond)
		c, err := net.DialTimeout("tcp", fmt.Sprintf("127.0.0.1:%d", probePort), time.Second)
		if err == nil {
			buf := make([]byte, 2)
			_ = c.SetReadDeadline(time.Now().Add(2 * time.Second))
			n, _ := io.ReadFull(c, buf)
			reached = n == 2 && string(buf) == "ok"
			c.Close()
		}
	}
	if !reached {
		warn("Docker Desktop's host networking is off.")
		info("The server's containers use host networking, so phones and SIP providers")
		info("can reach them. Turn it on in Docker Desktop:")
		info("  Settings > Resources > Network > \"Enable host networking\" (Docker Desktop 4.34 or later)")
		info("then Apply & restart, and run " + self + " again.")
		return errors.New("host networking is not on")
	}
	ok("Host networking reaches Windows")
	return nil
}

// --- the code ----------------------------------------------------------------

func fetchCode(dir, branch string) error {
	if fi, err := os.Stat(filepath.Join(dir, ".git")); err == nil && fi.IsDir() {
		if _, err := exec.LookPath("git"); err == nil {
			info("Updating the git checkout in " + dir)
			for _, a := range [][]string{
				{"-C", dir, "-c", "core.autocrlf=false", "fetch", "--quiet", "origin", branch},
				{"-C", dir, "-c", "core.autocrlf=false", "merge", "--ff-only", "--quiet", "FETCH_HEAD"},
			} {
				if err := command("git", a...); err != nil {
					return fmt.Errorf("could not update %s with git (local changes?): %v", dir, err)
				}
			}
			ok("Up to date")
			return nil
		}
	}
	if entries, err := os.ReadDir(dir); err == nil && len(entries) > 0 {
		if _, err := os.Stat(filepath.Join(dir, "setup.sh")); err != nil {
			return fmt.Errorf("%s is not empty and is not the server; choose another folder with --dir", dir)
		}
		info("Updating " + dir + " (your saved answers are kept)")
	} else {
		info("Downloading into " + dir)
	}
	url := fmt.Sprintf("%s/archive/%s.zip", repo, branch)
	if dryRun {
		info("(dry run) would download " + url)
		return nil
	}
	data, err := download(url)
	if err != nil {
		return err
	}
	n, err := unzipInto(data, dir)
	if err != nil {
		return err
	}
	ok(fmt.Sprintf("%d files in place", n))
	return nil
}

func download(url string) ([]byte, error) {
	client := &http.Client{Timeout: 10 * time.Minute}
	resp, err := client.Get(url)
	if err != nil {
		return nil, fmt.Errorf("download failed: %v", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("download failed: %s (%s)", resp.Status, url)
	}
	return io.ReadAll(resp.Body)
}

// The zip's one top folder goes into dir, byte for byte (Linux line endings
// kept: setup.sh is run by bash), over whatever is there, except the saved
// answers.
func unzipInto(data []byte, dir string) (int, error) {
	zr, err := zip.NewReader(bytes.NewReader(data), int64(len(data)))
	if err != nil {
		return 0, fmt.Errorf("the download is not a zip: %v", err)
	}
	prefix := ""
	for _, f := range zr.File {
		if i := strings.Index(f.Name, "/"); i > 0 {
			prefix = f.Name[:i+1]
			break
		}
	}
	found := false
	for _, f := range zr.File {
		if f.Name == prefix+"setup.sh" {
			found = true
		}
	}
	if prefix == "" || !found {
		return 0, errors.New("the download does not look like the modem server")
	}
	root, err := filepath.Abs(dir)
	if err != nil {
		return 0, err
	}
	count := 0
	for _, f := range zr.File {
		rel := strings.TrimPrefix(f.Name, prefix)
		if rel == "" || rel == f.Name || rel == keepFolder || strings.HasPrefix(rel, keepFolder+"/") {
			continue
		}
		target := filepath.Join(root, filepath.FromSlash(rel))
		if target != root && !strings.HasPrefix(target, root+string(os.PathSeparator)) {
			return count, fmt.Errorf("unsafe path in the download: %s", f.Name)
		}
		if f.FileInfo().IsDir() {
			if err := os.MkdirAll(target, 0o755); err != nil {
				return count, err
			}
			continue
		}
		if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
			return count, err
		}
		if f.Mode()&os.ModeSymlink != 0 {
			continue
		}
		rc, err := f.Open()
		if err != nil {
			return count, err
		}
		out, err := os.OpenFile(target, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0o755)
		if err != nil {
			rc.Close()
			return count, err
		}
		_, err = io.Copy(out, rc)
		rc.Close()
		if cerr := out.Close(); err == nil {
			err = cerr
		}
		if err != nil {
			return count, err
		}
		count++
	}
	return count, nil
}

// --- this PC ----------------------------------------------------------------

// The address Windows would send from to the internet, and its network.
func lanAddress() (string, string) {
	var ip net.IP
	if c, err := net.Dial("udp4", "1.1.1.1:53"); err == nil {
		ip = c.LocalAddr().(*net.UDPAddr).IP
		c.Close()
	}
	ifaces, _ := net.Interfaces()
	if ip == nil {
		// No route out (yet): the best private IPv4 address of an adapter
		// that is up and not one of the virtual ones Hyper-V, WSL, Docker
		// and the like add -- a home network's 192.168 first, then 10, then
		// 172.16/12, which is where those virtual ones usually sit.
		best := 0
		for _, iface := range ifaces {
			if iface.Flags&net.FlagUp == 0 || iface.Flags&net.FlagLoopback != 0 || virtualAdapter(iface.Name) {
				continue
			}
			addrs, _ := iface.Addrs()
			for _, a := range addrs {
				n, ok := a.(*net.IPNet)
				if !ok || n.IP.To4() == nil || !n.IP.IsPrivate() {
					continue
				}
				v4 := n.IP.To4()
				score := 1
				switch v4[0] {
				case 192:
					score = 3
				case 10:
					score = 2
				}
				if score > best {
					best, ip = score, v4
				}
			}
		}
	}
	if ip == nil {
		return "", ""
	}
	for _, iface := range ifaces {
		addrs, _ := iface.Addrs()
		for _, a := range addrs {
			if n, ok := a.(*net.IPNet); ok && n.IP.Equal(ip) {
				network := &net.IPNet{IP: n.IP.Mask(n.Mask), Mask: n.Mask}
				return ip.String(), network.String()
			}
		}
	}
	return ip.String(), ""
}

// Adapters that are not the PC's own network connection.
func virtualAdapter(name string) bool {
	n := strings.ToLower(name)
	for _, s := range []string{"vethernet", "wsl", "docker", "hyper-v", "virtualbox", "vmware", "vbox", "tailscale", "zerotier", "loopback", "bluetooth", "br-", "veth"} {
		if strings.Contains(n, s) {
			return true
		}
	}
	return false
}

// --- setup.sh -----------------------------------------------------------------

func buildHelper() error {
	if dryRun {
		info("(dry run) would build " + helperTag)
		return nil
	}
	if exec.Command("docker", "image", "inspect", helperTag).Run() == nil {
		ok("Ready")
		return nil
	}
	info("Building it (once; a minute or two)...")
	cmd := exec.Command("docker", "build", "-t", helperTag, "-")
	cmd.Stdin = strings.NewReader(helperDockerfile)
	cmd.Stdout, cmd.Stderr = os.Stdout, os.Stderr
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("could not build the setup helper: %v", err)
	}
	ok("Ready")
	return nil
}

// Where Docker Desktop's engine finds a Windows folder: C:\Users\me\x is
// /run/desktop/mnt/host/c/Users/me/x in its VM.
func enginePath(dir string) (string, error) {
	vol := filepath.VolumeName(dir)
	if len(vol) != 2 || vol[1] != ':' {
		return "", fmt.Errorf("%s is not on a lettered drive; choose a folder such as C:\\V90 with --dir", dir)
	}
	rest := strings.ReplaceAll(strings.TrimPrefix(dir, vol), `\`, "/")
	return "/run/desktop/mnt/host/" + strings.ToLower(vol[:1]) + rest, nil
}

func runSetup(dir, lanIP, lanNet string, args []string) error {
	inside, err := enginePath(dir)
	if err != nil {
		return err
	}
	docker := []string{"run", "--rm", "-it", "--network", "host",
		"-v", "//var/run/docker.sock:/var/run/docker.sock",
		"-v", dir + ":" + inside,
		"-w", inside,
		"-e", "V90_LAN_IP=" + lanIP,
		"-e", "V90_LAN_NET=" + lanNet,
		"-e", "TERM=xterm-256color",
		helperTag, "bash", "./setup.sh"}
	docker = append(docker, args...)
	if dryRun {
		info("(dry run) would run: docker " + strings.Join(docker, " "))
		return nil
	}
	if err := command("docker", docker...); err != nil {
		return fmt.Errorf("setup.sh stopped with an error (see above): %v", err)
	}
	return nil
}

// --- the console -----------------------------------------------------------------

func command(name string, args ...string) error {
	cmd := exec.Command(name, args...)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = os.Stdin, os.Stdout, os.Stderr
	return cmd.Run()
}

var stdin = bufio.NewReader(os.Stdin)

func askYes(q string, def bool) bool {
	d := "Y/n"
	if !def {
		d = "y/N"
	}
	fmt.Printf("  %s [%s] ", q, d)
	line, _ := stdin.ReadString('\n')
	line = strings.ToLower(strings.TrimSpace(line))
	if line == "" {
		return def
	}
	return strings.HasPrefix(line, "y")
}

func title(s string) { fmt.Printf("\n== %s ==\n\n", s) }
func step(s string)  { fmt.Printf("\n> %s\n", s) }
func info(s string)  { fmt.Printf("  %s\n", s) }
func ok(s string)    { fmt.Printf("  OK: %s\n", s) }
func warn(s string)  { fmt.Printf("  ! %s\n", s) }
func fail(s string)  { fmt.Printf("Error: %s\n", s) }

func finish(code int) {
	if paused {
		fmt.Print("\nPress Enter to close.")
		_, _ = stdin.ReadString('\n')
	}
	os.Exit(code)
}
