package main

import (
	"bytes"
	"context"
	"errors"
	"io"
	"net"
	"net/netip"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"tailscale.com/ipn"
	"tailscale.com/ipn/ipnstate"
)

func TestValidateConfig(t *testing.T) {
	good := []Config{
		{ControlURL: "https://hs.example.com", StateDir: "/tmp/regina-hs"},
		{ControlURL: "https://hs.example.com:8443/", Hostname: "phone", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://localhost:8080", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://127.0.0.1:8080", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://192.168.1.50:8080", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://10.0.0.5:8080", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://172.16.0.5:8080", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://100.64.0.1:8080", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://[fd7a:115c:a1e0::1]:8080", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://headscale.local:8080", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://hs.home.arpa:8080", StateDir: "/tmp/regina-hs"},
	}
	for _, cfg := range good {
		got, err := ValidateConfig(cfg)
		if err != nil {
			t.Fatalf("expected valid config %+v, got error: %v", cfg, err)
		}
		if got.Hostname == "" {
			t.Fatalf("expected default hostname for %+v", cfg)
		}
		if strings.HasSuffix(got.ControlURL, "/") {
			t.Fatalf("expected trailing slash trimmed, got %q", got.ControlURL)
		}
	}

	bad := []Config{
		{ControlURL: "", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://headscale.example.com", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://8.8.8.8:8080", StateDir: "/tmp/regina-hs"},
		{ControlURL: "http://169.254.169.254:8080", StateDir: "/tmp/regina-hs"},
		{ControlURL: "ftp://hs.example.com", StateDir: "/tmp/regina-hs"},
		{ControlURL: "https://user:pass@hs.example.com", StateDir: "/tmp/regina-hs"},
		{ControlURL: "https://hs.example.com?foo=bar", StateDir: "/tmp/regina-hs"},
		{ControlURL: "https://hs.example.com", StateDir: ""},
		{ControlURL: "https://hs.example.com", StateDir: "/"},
		{ControlURL: "https://hs.example.com", StateDir: "../.."},
		{ControlURL: "https://hs.example.com", StateDir: "relative/state"},
		{ControlURL: "https://hs.example.com", StateDir: "/tmp"},
		{ControlURL: "https://hs.example.com", StateDir: "/etc"},
	}
	for _, cfg := range bad {
		if _, err := ValidateConfig(cfg); err == nil {
			t.Fatalf("expected error for invalid config %+v", cfg)
		}
	}
}

func TestLogRedactionAndRingCapacity(t *testing.T) {
	ring := newLogRing(4)
	ring.addSecret("super-secret-custom-key-999")
	ring.Appendf("auth with tskey-auth-k123456-abcdef and Bearer eyJhbGciOi.payload.sig")
	ring.Appendf("custom auth_key=mysecretval and super-secret-custom-key-999")

	lines := ring.Drain()
	if len(lines) != 2 {
		t.Fatalf("expected 2 lines, got %d", len(lines))
	}
	joined := strings.Join(lines, "\n")
	for _, forbidden := range []string{"k123456", "eyJhbGciOi", "mysecretval", "super-secret-custom-key-999"} {
		if strings.Contains(joined, forbidden) {
			t.Fatalf("log leaked secret %q in: %s", forbidden, joined)
		}
	}
	if !strings.Contains(joined, "[REDACTED]") {
		t.Fatalf("expected [REDACTED] marker in: %s", joined)
	}

	// Second drain must be empty.
	if again := ring.Drain(); len(again) != 0 {
		t.Fatalf("expected empty drain, got %v", again)
	}

	// Capacity bound keeps newest 4 lines.
	for i := range 10 {
		ring.Appendf("line-%d", i)
	}
	bounded := ring.Drain()
	if len(bounded) != 4 {
		t.Fatalf("expected 4 bounded lines, got %d", len(bounded))
	}
	if !strings.HasSuffix(bounded[0], "line-6") || !strings.HasSuffix(bounded[3], "line-9") {
		t.Fatalf("unexpected ring order: %v", bounded)
	}
}

type mockDialer struct {
	dialFn func(ctx context.Context, network, address string) (net.Conn, error)
}

func (m *mockDialer) Dial(ctx context.Context, network, address string) (net.Conn, error) {
	return m.dialFn(ctx, network, address)
}

func TestUDPRelayRoundTripSpoofDropAndClose(t *testing.T) {
	// Spin up a local UDP echo server to represent the remote tailnet host.
	remoteEcho, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 0})
	if err != nil {
		t.Fatalf("listen echo udp: %v", err)
	}
	defer remoteEcho.Close()

	var receivedCount atomic.Int32
	go func() {
		buf := make([]byte, 65535)
		for {
			n, addr, err := remoteEcho.ReadFromUDP(buf)
			if err != nil {
				return
			}
			receivedCount.Add(1)
			resp := append([]byte("echo:"), buf[:n]...)
			_, _ = remoteEcho.WriteToUDP(resp, addr)
		}
	}()

	b := NewBridge()
	b.testDialer = &mockDialer{
		dialFn: func(ctx context.Context, network, address string) (net.Conn, error) {
			if network != "udp" {
				return nil, errors.New("expected udp")
			}
			return net.Dial("udp4", remoteEcho.LocalAddr().String())
		},
	}

	relayID, localAddr, err := b.OpenUDPRelay("100.64.0.7:4433", 2*time.Second)
	if err != nil {
		t.Fatalf("OpenUDPRelay: %v", err)
	}
	if st := b.Status(); st.ActiveRelays != 1 {
		t.Fatalf("expected 1 active relay, got %d", st.ActiveRelays)
	}

	// Legitimate client binds a loopback UDP socket and sends datagrams.
	client, err := net.Dial("udp4", localAddr)
	if err != nil {
		t.Fatalf("dial relay: %v", err)
	}
	defer client.Close()

	payload := []byte("hello-quic-initial")
	if _, err := client.Write(payload); err != nil {
		t.Fatalf("client write: %v", err)
	}
	_ = client.SetReadDeadline(time.Now().Add(2 * time.Second))
	reply := make([]byte, 1024)
	n, err := client.Read(reply)
	if err != nil {
		t.Fatalf("client read: %v", err)
	}
	if got := string(reply[:n]); got != "echo:hello-quic-initial" {
		t.Fatalf("unexpected echo reply: %q", got)
	}

	// Spoofed packet from a second local UDP port must be dropped.
	spoof, err := net.Dial("udp4", localAddr)
	if err != nil {
		t.Fatalf("dial spoof: %v", err)
	}
	defer spoof.Close()
	beforeCount := receivedCount.Load()
	_, _ = spoof.Write([]byte("spoofed-packet"))
	time.Sleep(80 * time.Millisecond)
	if afterCount := receivedCount.Load(); afterCount != beforeCount {
		t.Fatalf("spoofed packet was forwarded (%d -> %d)", beforeCount, afterCount)
	}

	// Clean close is idempotent.
	b.CloseRelay(relayID)
	b.CloseRelay(relayID)
	if st := b.Status(); st.ActiveRelays != 0 {
		t.Fatalf("expected 0 active relays after close, got %d", st.ActiveRelays)
	}
}

func TestTCPRelayHalfCloseAndCleanClose(t *testing.T) {
	// Remote TCP server reads until EOF (half-close), then writes response and closes.
	remoteLn, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 0})
	if err != nil {
		t.Fatalf("listen remote tcp: %v", err)
	}
	defer remoteLn.Close()

	go func() {
		for {
			conn, err := remoteLn.AcceptTCP()
			if err != nil {
				return
			}
			go func(c *net.TCPConn) {
				defer c.Close()
				data, err := io.ReadAll(c)
				if err != nil {
					return
				}
				_, _ = c.Write(append([]byte("ack:"), data...))
				_ = c.CloseWrite()
			}(conn)
		}
	}()

	b := NewBridge()
	b.testDialer = &mockDialer{
		dialFn: func(ctx context.Context, network, address string) (net.Conn, error) {
			if network != "tcp" {
				return nil, errors.New("expected tcp")
			}
			var d net.Dialer
			return d.DialContext(ctx, "tcp4", remoteLn.Addr().String())
		},
	}

	relayID, localAddr, err := b.OpenTCPRelay("mybox.tailnet.ts.net:4434", 2*time.Second)
	if err != nil {
		t.Fatalf("OpenTCPRelay: %v", err)
	}

	conn, err := net.DialTimeout("tcp4", localAddr, 2*time.Second)
	if err != nil {
		t.Fatalf("dial local tcp relay: %v", err)
	}
	tcpConn := conn.(*net.TCPConn)
	payload := bytes.Repeat([]byte("regina-tcp-stream-"), 64)
	if _, err := tcpConn.Write(payload); err != nil {
		t.Fatalf("write payload: %v", err)
	}
	// Trigger half-close; remote must see EOF, then send ack back.
	if err := tcpConn.CloseWrite(); err != nil {
		t.Fatalf("CloseWrite: %v", err)
	}
	_ = tcpConn.SetReadDeadline(time.Now().Add(2 * time.Second))
	got, err := io.ReadAll(tcpConn)
	_ = tcpConn.Close()
	if err != nil {
		t.Fatalf("ReadAll: %v", err)
	}
	want := append([]byte("ack:"), payload...)
	if !bytes.Equal(got, want) {
		t.Fatalf("tcp relay mismatch: got %d bytes, want %d bytes", len(got), len(want))
	}

	// Listener must be closed after single accept; a second dial should fail.
	if c2, err := net.DialTimeout("tcp4", localAddr, 200*time.Millisecond); err == nil {
		_ = c2.Close()
		t.Fatalf("expected single-accept listener to reject second connection")
	}

	b.CloseRelay(relayID)
	if st := b.Status(); st.ActiveRelays != 0 {
		t.Fatalf("expected 0 active relays, got %d", st.ActiveRelays)
	}
}

func TestTCPRelayIdleTimeoutCleansUp(t *testing.T) {
	b := NewBridge()
	b.testDialer = &mockDialer{
		dialFn: func(ctx context.Context, network, address string) (net.Conn, error) {
			return nil, errors.New("should not dial when nobody connects")
		},
	}

	_, _, err := b.OpenTCPRelay("100.64.0.9:4434", 120*time.Millisecond)
	if err != nil {
		t.Fatalf("OpenTCPRelay: %v", err)
	}

	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		if b.Status().ActiveRelays == 0 {
			return
		}
		time.Sleep(25 * time.Millisecond)
	}
	t.Fatalf("expected leaked tcp relay to clean up after idle timeout, still have %d", b.Status().ActiveRelays)
}

type fakeWatcher struct {
	ch     chan ipn.Notify
	closed atomic.Bool
}

func (w *fakeWatcher) Next() (ipn.Notify, error) {
	n, ok := <-w.ch
	if !ok {
		return ipn.Notify{}, io.EOF
	}
	return n, nil
}

func (w *fakeWatcher) Close() error {
	if w.closed.CompareAndSwap(false, true) {
		close(w.ch)
	}
	return nil
}

type fakeBackend struct {
	mu       sync.Mutex
	watcher  *fakeWatcher
	status   *ipnstate.Status
	started  atomic.Int32
	closed   atomic.Int32
	loggedOut atomic.Int32
}

func newFakeBackend() *fakeBackend {
	return &fakeBackend{
		watcher: &fakeWatcher{ch: make(chan ipn.Notify, 16)},
		status: &ipnstate.Status{
			TailscaleIPs: []netip.Addr{
				netip.MustParseAddr("100.64.0.42"),
				netip.MustParseAddr("fd7a:115c:a1e0::42"),
			},
			Self: &ipnstate.PeerStatus{
				DNSName: "phone.example.ts.net.",
				Relay:   "fra",
			},
			CurrentTailnet: &ipnstate.TailnetStatus{
				Name: "example.ts.net",
			},
		},
	}
}

func (f *fakeBackend) Start() error {
	f.started.Add(1)
	return nil
}

func (f *fakeBackend) Close() error {
	f.closed.Add(1)
	_ = f.watcher.Close()
	return nil
}

func (f *fakeBackend) Dial(ctx context.Context, network, address string) (net.Conn, error) {
	return nil, errors.New("not implemented in fake")
}

func (f *fakeBackend) Watch(ctx context.Context) (EventWatcher, error) {
	return f.watcher, nil
}

func (f *fakeBackend) Status(ctx context.Context) (*ipnstate.Status, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.status, nil
}

func (f *fakeBackend) Logout(ctx context.Context) error {
	f.loggedOut.Add(1)
	return nil
}

func waitForState(t *testing.T, b *Bridge, want string) Status {
	t.Helper()
	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		st := b.Status()
		if st.State == want {
			return st
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatalf("timed out waiting for state %q (got %+v)", want, b.Status())
	return Status{}
}

func TestLifecycleTransitionsRestartAndLogout(t *testing.T) {
	stateDir := t.TempDir()
	dummyState := filepath.Join(stateDir, "tailscaled.state")
	if err := os.WriteFile(dummyState, []byte("secret-node-key"), 0600); err != nil {
		t.Fatalf("write dummy state: %v", err)
	}

	var mu sync.Mutex
	var created []*fakeBackend
	b := newBridgeWithFactory(func(cfg Config, logf func(string, ...any)) Backend {
		fb := newFakeBackend()
		mu.Lock()
		created = append(created, fb)
		mu.Unlock()
		return fb
	})

	cfg1 := Config{
		ControlURL: "https://hs.example.com",
		Hostname:   "pixel",
		StateDir:   stateDir,
		AuthKey:    "tskey-auth-supersecret",
	}
	if err := b.Start(cfg1); err != nil {
		t.Fatalf("Start cfg1: %v", err)
	}

	// Same config Start is a no-op.
	if err := b.Start(cfg1); err != nil {
		t.Fatalf("Start cfg1 duplicate: %v", err)
	}
	mu.Lock()
	fb1 := created[0]
	nCreated := len(created)
	mu.Unlock()
	if nCreated != 1 {
		t.Fatalf("expected same-config Start to be a no-op, created=%d", nCreated)
	}

	// Drive state transitions: NeedsLogin -> Starting (connecting) -> Running.
	needsLogin := ipn.NeedsLogin
	loginURL := "https://hs.example.com/register/abc123"
	fb1.watcher.ch <- ipn.Notify{State: &needsLogin, BrowseToURL: &loginURL}
	st := waitForState(t, b, StateNeedsLogin)
	if st.BrowseToURL != loginURL {
		t.Fatalf("expected browse_to_url %q, got %q", loginURL, st.BrowseToURL)
	}

	starting := ipn.Starting
	fb1.watcher.ch <- ipn.Notify{State: &starting}
	waitForState(t, b, StateConnecting)

	running := ipn.Running
	fb1.watcher.ch <- ipn.Notify{State: &running}
	st = waitForState(t, b, StateRunning)
	if st.IPv4 != "100.64.0.42" || st.IPv6 != "fd7a:115c:a1e0::42" {
		t.Fatalf("unexpected IPs: %+v", st)
	}
	if st.MagicDNSName != "phone.example.ts.net" || st.TailnetName != "example.ts.net" || st.DERPRegion != "fra" {
		t.Fatalf("unexpected metadata: %+v", st)
	}
	if st.BrowseToURL != "" {
		t.Fatalf("expected browse_to_url cleared when running, got %q", st.BrowseToURL)
	}

	// Start with different config stops fb1 and starts fb2.
	cfg2 := cfg1
	cfg2.Hostname = "pixel-2"
	if err := b.Start(cfg2); err != nil {
		t.Fatalf("Start cfg2: %v", err)
	}
	if fb1.closed.Load() != 1 {
		t.Fatalf("expected fb1 to be closed on config change")
	}

	mu.Lock()
	fb2 := created[1]
	mu.Unlock()
	fb2.watcher.ch <- ipn.Notify{State: &running}
	waitForState(t, b, StateRunning)

	// Logout calls backend Logout, closes backend, removes state files inside stateDir.
	if err := b.Logout(); err != nil {
		t.Fatalf("Logout: %v", err)
	}
	if fb2.loggedOut.Load() != 1 || fb2.closed.Load() != 1 {
		t.Fatalf("expected fb2 logout+close, got logout=%d close=%d", fb2.loggedOut.Load(), fb2.closed.Load())
	}
	if st := b.Status(); st.State != StateStopped {
		t.Fatalf("expected stopped after logout, got %+v", st)
	}
	if _, err := os.Stat(dummyState); !os.IsNotExist(err) {
		t.Fatalf("expected dummy state file removed on logout, stat err=%v", err)
	}
	// State directory itself still exists.
	if info, err := os.Stat(stateDir); err != nil || !info.IsDir() {
		t.Fatalf("expected stateDir to remain a directory, err=%v", err)
	}
}

func TestConcurrentRelayOpenCloseUnderRace(t *testing.T) {
	remoteEcho, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 0})
	if err != nil {
		t.Fatalf("listen udp: %v", err)
	}
	defer remoteEcho.Close()

	b := NewBridge()
	b.testDialer = &mockDialer{
		dialFn: func(ctx context.Context, network, address string) (net.Conn, error) {
			return net.Dial("udp4", remoteEcho.LocalAddr().String())
		},
	}

	var wg sync.WaitGroup
	for range 12 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			id, _, err := b.OpenUDPRelay("100.64.0.7:4433", time.Second)
			if err != nil {
				t.Errorf("OpenUDPRelay: %v", err)
				return
			}
			time.Sleep(10 * time.Millisecond)
			b.CloseRelay(id)
		}()
	}
	wg.Wait()
	b.CloseAllRelays()
	if st := b.Status(); st.ActiveRelays != 0 {
		t.Fatalf("expected 0 active relays, got %d", st.ActiveRelays)
	}
}

func TestStateDirRejectsSymlinkRelativeTraversalAndHome(t *testing.T) {
	base := t.TempDir()
	targetDir := filepath.Join(base, "real-target")
	if err := os.MkdirAll(targetDir, 0700); err != nil {
		t.Fatalf("mkdir target: %v", err)
	}
	sentinel := filepath.Join(targetDir, "keep-me.txt")
	if err := os.WriteFile(sentinel, []byte("precious"), 0600); err != nil {
		t.Fatalf("write sentinel: %v", err)
	}
	symlinkDir := filepath.Join(base, "symlink-state")
	if err := os.Symlink(targetDir, symlinkDir); err != nil {
		t.Fatalf("symlink: %v", err)
	}

	// Symlink state_dir must be rejected by both ValidateConfig and cleanStateDir.
	if _, err := ValidateConfig(Config{ControlURL: "https://hs.example.com", StateDir: symlinkDir}); err == nil {
		t.Fatalf("expected symlink state_dir to be rejected")
	}
	if err := cleanStateDir(symlinkDir); err == nil {
		t.Fatalf("expected cleanStateDir to reject symlink state_dir")
	}
	if _, err := os.Stat(sentinel); err != nil {
		t.Fatalf("sentinel behind symlink must remain untouched: %v", err)
	}

	// Relative traversal must be rejected.
	for _, rel := range []string{"../..", "./state", "foo/../bar"} {
		if _, err := ValidateConfig(Config{ControlURL: "https://hs.example.com", StateDir: rel}); err == nil {
			t.Fatalf("expected relative state_dir %q to be rejected", rel)
		}
		if err := cleanStateDir(rel); err == nil {
			t.Fatalf("expected cleanStateDir to reject relative path %q", rel)
		}
	}

	// $HOME must be rejected.
	if home, err := os.UserHomeDir(); err == nil && home != "" {
		if _, err := ValidateConfig(Config{ControlURL: "https://hs.example.com", StateDir: home}); err == nil {
			t.Fatalf("expected $HOME (%q) state_dir to be rejected", home)
		}
		if err := cleanStateDir(home); err == nil {
			t.Fatalf("expected cleanStateDir to reject $HOME (%q)", home)
		}
	}
}

func TestConcurrentLifecycleStartStopLogoutUnderRace(t *testing.T) {
	stateDir := t.TempDir()
	var mu sync.Mutex
	var created []*fakeBackend

	b := newBridgeWithFactory(func(cfg Config, logf func(string, ...any)) Backend {
		fb := newFakeBackend()
		mu.Lock()
		created = append(created, fb)
		mu.Unlock()
		return fb
	})

	var wg sync.WaitGroup
	for i := range 8 {
		wg.Add(1)
		go func(worker int) {
			defer wg.Done()
			for j := range 10 {
				switch (worker + j) % 3 {
				case 0:
					_ = b.Start(Config{
						ControlURL: "https://hs.example.com",
						Hostname:   "node-" + string(rune('a'+(j%4))),
						StateDir:   stateDir,
					})
				case 1:
					_ = b.Stop()
				case 2:
					_ = b.Logout()
				}
				_ = b.Status()
			}
		}(i)
	}
	wg.Wait()

	if err := b.Stop(); err != nil {
		t.Fatalf("final Stop: %v", err)
	}
	if st := b.Status(); st.State != StateStopped {
		t.Fatalf("expected stopped after final Stop, got %+v", st)
	}

	// Every backend that was started must have been closed cleanly (no leaks).
	mu.Lock()
	defer mu.Unlock()
	for idx, fb := range created {
		if fb.started.Load() != fb.closed.Load() {
			t.Fatalf("backend #%d leaked: started=%d closed=%d", idx, fb.started.Load(), fb.closed.Load())
		}
	}
}

func TestUDPRelayTeardownOnRemoteClose(t *testing.T) {
	// net.Pipe simulates a remote tsnet UDP conn that can be closed abruptly.
	remoteSide, relaySide := net.Pipe()
	defer remoteSide.Close()

	b := NewBridge()
	b.testDialer = &mockDialer{
		dialFn: func(ctx context.Context, network, address string) (net.Conn, error) {
			return relaySide, nil
		},
	}

	_, localAddr, err := b.OpenUDPRelay("100.64.0.7:4433", 2*time.Second)
	if err != nil {
		t.Fatalf("OpenUDPRelay: %v", err)
	}
	if st := b.Status(); st.ActiveRelays != 1 {
		t.Fatalf("expected 1 active relay, got %d", st.ActiveRelays)
	}

	// Send one packet so clientAddr is learned and Remote->Local loop enters Read().
	client, err := net.Dial("udp4", localAddr)
	if err != nil {
		t.Fatalf("dial local relay: %v", err)
	}
	defer client.Close()

	readReady := make(chan struct{})
	go func() {
		buf := make([]byte, 64)
		_, _ = remoteSide.Read(buf)
		close(readReady)
	}()

	if _, err := client.Write([]byte("ping")); err != nil {
		t.Fatalf("write ping: %v", err)
	}
	<-readReady

	// Close the remote connection; the UDP relay must tear down and unregister itself.
	_ = remoteSide.Close()

	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		if b.Status().ActiveRelays == 0 {
			return
		}
		time.Sleep(15 * time.Millisecond)
	}
	t.Fatalf("expected UDP relay to tear down on remote close, still have %d active relays", b.Status().ActiveRelays)
}
