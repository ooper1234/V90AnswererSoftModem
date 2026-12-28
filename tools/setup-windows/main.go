// setup.exe: the V.90 modem server's installer for Windows.
//
// The server is Linux containers (Asterisk, the pacer and the modem
// answerer) on host networking, and setup.sh is what configures and starts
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
	"regexp"
	"runtime"
	"strings"
	"time"
)

const (
	repo       = "https://github.com/ooper1234/V90AnswererSoftModem"
	helperTag  = "v90-setup-helper:2"
	probePort  = 39871
	dockerExe  = `C:\Program Files\Docker\Docker\Docker Desktop.exe`
	keepFolder = "deploy/generated"
)

// The helper: Docker's own CLI image (with Compose), and what setup.sh
// uses besides.
const helperDockerfile = `FROM docker:27.5.1-cli
RUN apk add --no-cache bash python3 curl iproute2 coreutils gawk grep sed tar openssl \
 && (docker compose version >/dev/null 2>&1 || apk add --no-cache docker-cli-compose)
`

// The Release's version, set by build.sh (-X main.version=v1.0.1).
var version = "dev"

// The commands setup.sh takes after its questions are done.
var commands = map[string]string{
	"status":    "is it running? recent calls, and how to connect",
	"logs":      "watch the server work (Ctrl-C stops watching)",
	"user":      "PPP users: user add NAME, user list, user password NAME, user remove NAME",
	"restart":   "restart it",
	"stop":      "stop answering calls",
	"uninstall": "remove its containers and images (settings stay)",
}

var commandOrder = []string{"status", "logs", "user", "restart", "stop", "uninstall"}

var (
	dryRun bool
	paused = true
	// Where this program is, to tell the person how to run it again.
	selfPath = func() string {
		if p, err := os.Executable(); err == nil {
			return p
		}
		return os.Args[0]
	}()
	stepN, stepTotal int
	// This program's own file name, as the person who ran it knows it
	// (a Release may call it Windows_Install.exe).
	self = filepath.Base(os.Args[0])
)

func usage() {
	w := flag.CommandLine.Output()
	fmt.Fprintf(w, "V.90 modem server installer for Windows (%s)\n\n", version)
	fmt.Fprintf(w, "  %s %-10s %s\n", self, "", "install, update, or change settings")
	for _, c := range commandOrder {
		fmt.Fprintf(w, "  %s %-10s %s\n", self, c, commands[c])
	}
	fmt.Fprintf(w, "\nOptions (before the command):\n")
	flag.PrintDefaults()
}

// How to run this program again from a Command Prompt, path and all.
func runAgain(cmd string) string {
	p := selfPath
	if strings.ContainsAny(p, " &()") {
		p = `"` + p + `"`
	}
	if cmd != "" {
		p += " " + cmd
	}
	return p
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

	title(fmt.Sprintf("V.90 modem server setup for Windows (%s)", version))
	if len(args) > 0 {
		if args[0] == "help" {
			flag.Usage()
			finish(0)
		}
		if _, known := commands[args[0]]; !known {
			fail(fmt.Sprintf("%q is not a command this program knows.", args[0]))
			fmt.Println()
			flag.Usage()
			finish(2)
		}
	}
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
		return errors.New("this is the Windows installer; on Linux use Linux_Install from the Releases page")
	}
	dir, err := filepath.Abs(dir)
	if err != nil {
		return err
	}
	setupOnly := len(args) == 0
	stepTotal = 5
	if setupOnly {
		stepTotal = 6
		info("This puts a dial-up modem server on this PC:")
		info("  - checks Docker Desktop (it runs the server) and its settings")
		info("  - downloads the server into " + dir)
		info("  - asks a few questions about your setup (a few minutes)")
		info("  - builds and starts the server")
		info("")
		info("You need an internet connection and several GB of free disk space.")
		info("To install somewhere else, close this window and run from a Command Prompt:")
		info("  " + runAgain(`--dir D:\V90`))
		if !dryRun {
			fmt.Print("\n  Press Enter to start (or close this window to cancel). ")
			_, _ = stdin.ReadString('\n')
		}
	}

	step("Docker Desktop")
	if err := ensureDocker(); err != nil {
		return err
	}
	if setupOnly {
		step("Docker Desktop's host networking")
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
		toModem := false
		if faxOnly(dir) {
			warn("The server in " + dir + " was set up for faxes only. Newer versions")
			warn("answer modems only; the fax server is now a project of its own:")
			warn("  https://github.com/ooper1234/FaxSoftModemServer")
			if !askYes("Turn this one into a modem server instead?", false) {
				info("Nothing was changed; it goes on receiving faxes as it is.")
				return nil
			}
			toModem = true
		}
		if err := fetchCode(dir, branch); err != nil {
			return err
		}
		if toModem && !dryRun {
			if err := faxToModem(dir); err != nil {
				return err
			}
		}
	}

	step("Finding this PC's network address")
	lanIP, lanNet := lanAddress()
	if lanIP == "" {
		warn("Could not find this PC's network address; the setup will ask for it.")
	} else {
		ok(fmt.Sprintf("This PC is %s on the network %s", lanIP, lanNet))
	}

	step("Preparing the setup helper")
	if err := buildHelper(); err != nil {
		return err
	}

	if setupOnly {
		step("Questions, then building and starting the server")
		info("If Windows Firewall asks about Docker Desktop, tick \"Private networks\" and")
		info("click Allow, so your ATA and SIP provider can reach the server.")
	} else {
		step("Running: " + args[0])
	}
	if err := runSetup(dir, lanIP, lanNet, args); err != nil {
		return err
	}
	if setupOnly && !dryRun {
		fmt.Println()
		info("Later, to check on or control the server, open a Command Prompt and run:")
		for _, c := range commandOrder {
			info("  " + runAgain(c))
			info("      " + commands[c])
		}
		info("Running " + self + " again (double-click) changes settings or updates it.")
	}
	return nil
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
			info("")
			info("Docker Desktop is installed. Next:")
			info("  1. If Windows asks you to restart or sign out, do that.")
			info("  2. Open Docker Desktop from the Start menu and accept its terms.")
			info("  3. Run " + self + " again: it carries on from here.")
			return fmt.Errorf("Docker Desktop was just installed; run %s again once it has started", self)
		}
		info("Install Docker Desktop from that page (the default options are fine),")
		info("open it once, then run " + self + " again.")
		return fmt.Errorf("Docker Desktop is needed")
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
		fmt.Print("  Waiting for Docker to be ready (up to 3 minutes)")
		deadline := time.Now().Add(3 * time.Minute)
		for !dockerUp() {
			if time.Now().After(deadline) {
				fmt.Println()
				warn("Docker is still not ready.")
				info("Open Docker Desktop and wait until it says \"Engine running\".")
				if !askYes("Is it running now? (Enter checks again)", true) || !dockerUp() {
					return fmt.Errorf("Docker did not start; open Docker Desktop, wait until it is running, then run %s again", self)
				}
				break
			}
			fmt.Print(".")
			time.Sleep(3 * time.Second)
		}
		fmt.Println()
	}
	out, _ := exec.Command("docker", "info", "--format", "{{.OSType}}").Output()
	if strings.TrimSpace(string(out)) != "linux" {
		return fmt.Errorf("Docker Desktop is set to Windows containers. Right-click the whale icon by the clock, choose \"Switch to Linux containers...\", then run %s again", self)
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
	for {
		reached, err := hostNetworkingWorks()
		if err != nil {
			return err
		}
		if reached {
			ok("Host networking is on")
			return nil
		}
		warn("Docker Desktop's \"host networking\" setting is off. The server needs it so")
		warn("your ATA and SIP provider can reach it. To turn it on:")
		info("  1. Open Docker Desktop and click the gear icon (Settings) at the top.")
		info("  2. Go to Resources, then Network.")
		info("  3. Tick \"Enable host networking\" and click \"Apply & restart\".")
		info("     (No such box? Update Docker Desktop: it needs version 4.34 or later.)")
		if !askYes("Done? Press Enter to check again (n stops)", true) {
			return errors.New("host networking is not on")
		}
		fmt.Print("  Waiting for Docker to come back")
		for i := 0; i < 60 && !dockerUp(); i++ {
			fmt.Print(".")
			time.Sleep(3 * time.Second)
		}
		fmt.Println()
	}
}

// hostNetworkingWorks: whether a host-network container's port reaches Windows.
func hostNetworkingWorks() (bool, error) {
	name := fmt.Sprintf("v90-netcheck-%d", os.Getpid())
	start := exec.Command("docker", "run", "-d", "--rm", "--name", name, "--network", "host",
		"busybox:1.36.1", "sh", "-c", fmt.Sprintf("echo ok | nc -l -p %d", probePort))
	if out, err := start.CombinedOutput(); err != nil {
		return false, fmt.Errorf("could not start a test container (is the internet connection up?): %v\n%s", err, out)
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
	return reached, nil
}

// --- the code ----------------------------------------------------------------

// Set up for faxes only, by a version that still had them? Asked before the
// code it runs on is replaced.
var faxOnlyLine = regexp.MustCompile(`(?m)^LINE_MODE=fax\r?$`)

func settingsFile(dir string) string {
	return filepath.Join(dir, "deploy", "generated", "settings.env")
}

func faxOnly(dir string) bool {
	b, err := os.ReadFile(settingsFile(dir))
	return err == nil && faxOnlyLine.Match(b)
}

func faxToModem(dir string) error {
	b, err := os.ReadFile(settingsFile(dir))
	if err != nil {
		return err
	}
	return os.WriteFile(settingsFile(dir), faxOnlyLine.ReplaceAll(b, []byte("LINE_MODE=modem")), 0o600)
}

func fetchCode(dir, branch string) error {
	if fi, err := os.Stat(filepath.Join(dir, ".git")); err == nil && fi.IsDir() {
		if _, err := exec.LookPath("git"); err == nil {
			info("Updating the git checkout in " + dir)
			for _, a := range [][]string{
				{"-C", dir, "-c", "core.autocrlf=false", "fetch", "--quiet", "origin", branch},
				{"-C", dir, "-c", "core.autocrlf=false", "merge", "--ff-only", "--quiet", "FETCH_HEAD"},
			} {
				if err := command("git", a...); err != nil {
					return fmt.Errorf("could not update %s with git (%v), most often because files there were edited.\n"+
						"       Put the edits aside (git stash, in that folder) and run this again, or install\n"+
						"       into a new folder: %s", dir, err, runAgain(`--dir C:\V90-new`))
				}
			}
			ok("Up to date")
			return nil
		}
	}
	if entries, err := os.ReadDir(dir); err == nil && len(entries) > 0 {
		if _, err := os.Stat(filepath.Join(dir, "setup.sh")); err != nil {
			return fmt.Errorf("%s already has other files in it, so nothing was put there.\n"+
				"       Choose an empty or new folder, from a Command Prompt: %s", dir, runAgain(`--dir C:\V90`))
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
		return nil, fmt.Errorf("the download failed (%v); check the internet connection and run %s again", err, self)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("download failed: %s (%s)", resp.Status, url)
	}
	pr := &progress{r: resp.Body}
	data, err := io.ReadAll(pr)
	fmt.Printf("\r  Downloaded %.1f MB              \n", float64(pr.n)/1e6)
	if err != nil {
		return nil, fmt.Errorf("the download stopped part way (%v); check the internet connection and run %s again", err, self)
	}
	return data, nil
}

// progress shows how much of a download has arrived.
type progress struct {
	r     io.Reader
	n     int64
	shown int64
}

func (p *progress) Read(b []byte) (int, error) {
	n, err := p.r.Read(b)
	p.n += int64(n)
	if p.n-p.shown >= 1<<20 {
		p.shown = p.n
		fmt.Printf("\r  Downloading... %.1f MB", float64(p.n)/1e6)
	}
	return n, err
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
	info("Preparing the small helper that runs the setup (first time only; a minute")
	info("or two)...")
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
		// What setup.sh tells the person to run: this program, not setup.sh.
		"-e", "V90_SETUP_CMD=" + self,
		helperTag, "bash", "./setup.sh"}
	docker = append(docker, args...)
	if dryRun {
		info("(dry run) would run: docker " + strings.Join(docker, " "))
		return nil
	}
	if err := command("docker", docker...); err != nil {
		return fmt.Errorf("the setup stopped with an error; the messages above say why (%v)", err)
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
func step(s string) {
	stepN++
	fmt.Printf("\n----------------------------------------------------------------------\n")
	fmt.Printf("Step %d of %d: %s\n", stepN, stepTotal, s)
}
func info(s string) { fmt.Printf("  %s\n", s) }
func ok(s string)   { fmt.Printf("  [OK] %s\n", s) }
func warn(s string) { fmt.Printf("  [!] %s\n", s) }
func fail(s string) { fmt.Printf("Error: %s\n", s) }

func finish(code int) {
	if paused {
		if code == 0 {
			fmt.Print("\nFinished. Press Enter to close this window.")
		} else {
			fmt.Print("\nSomething needs fixing (see above). Press Enter to close this window.")
		}
		_, _ = stdin.ReadString('\n')
	}
	os.Exit(code)
}
