package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"tailscale.com/client/local"
	"tailscale.com/ipn"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tsnet"
)

const (
	StateStopped    = "stopped"
	StateStarting   = "starting"
	StateNeedsLogin = "needs_login"
	StateConnecting = "connecting"
	StateRunning    = "running"
	StateError      = "error"

	defaultLogCapacity = 256
	defaultHostname    = "regina"
)

// Config configures the embedded Headscale/Tailscale userspace client.
type Config struct {
	ControlURL string `json:"control_url"`
	Hostname   string `json:"hostname"`
	StateDir   string `json:"state_dir"`
	AuthKey    string `json:"auth_key,omitempty"`
	Ephemeral  bool   `json:"ephemeral,omitempty"`
}

// Status is the JSON snapshot returned by regina_tsnet_status.
type Status struct {
	State        string `json:"state"`
	ControlURL   string `json:"control_url"`
	Hostname     string `json:"hostname"`
	BrowseToURL  string `json:"browse_to_url"`
	IPv4         string `json:"ipv4"`
	IPv6         string `json:"ipv6"`
	MagicDNSName string `json:"magic_dns_name"`
	TailnetName  string `json:"tailnet_name"`
	DERPRegion   string `json:"derp_region"`
	ActiveRelays int    `json:"active_relays"`
	LastError    string `json:"last_error"`
}

// Dialer abstracts tsnet.Server.Dial so relay logic can be unit-tested
// deterministically without a live tailnet.
type Dialer interface {
	Dial(ctx context.Context, network, address string) (net.Conn, error)
}

// Backend abstracts tsnet.Server for lifecycle testing.
type Backend interface {
	Dialer
	Start() error
	Close() error
	Watch(ctx context.Context) (EventWatcher, error)
	Status(ctx context.Context) (*ipnstate.Status, error)
	Logout(ctx context.Context) error
}

// EventWatcher abstracts local.IPNBusWatcher.
type EventWatcher interface {
	Next() (ipn.Notify, error)
	Close() error
}

type backendFactory func(cfg Config, logf func(string, ...any)) Backend

type tsnetBackend struct {
	srv *tsnet.Server
	mu  sync.Mutex
	lc  *local.Client
}

func newTSNetBackend(cfg Config, logf func(string, ...any)) Backend {
	srv := &tsnet.Server{
		Dir:        cfg.StateDir,
		Hostname:   cfg.Hostname,
		ControlURL: cfg.ControlURL,
		AuthKey:    cfg.AuthKey,
		Ephemeral:  cfg.Ephemeral,
		UserLogf:   logf,
		Logf:       func(string, ...any) {},
	}
	return &tsnetBackend{srv: srv}
}

func (b *tsnetBackend) Start() error {
	if err := b.srv.Start(); err != nil {
		return err
	}
	lc, err := b.srv.LocalClient()
	if err != nil {
		return err
	}
	b.mu.Lock()
	b.lc = lc
	b.mu.Unlock()
	return nil
}

func (b *tsnetBackend) Close() error {
	return b.srv.Close()
}

func (b *tsnetBackend) Dial(ctx context.Context, network, address string) (net.Conn, error) {
	return b.srv.Dial(ctx, network, address)
}

func (b *tsnetBackend) localClient() (*local.Client, error) {
	b.mu.Lock()
	lc := b.lc
	b.mu.Unlock()
	if lc != nil {
		return lc, nil
	}
	lc, err := b.srv.LocalClient()
	if err != nil {
		return nil, err
	}
	b.mu.Lock()
	b.lc = lc
	b.mu.Unlock()
	return lc, nil
}

func (b *tsnetBackend) Watch(ctx context.Context) (EventWatcher, error) {
	lc, err := b.localClient()
	if err != nil {
		return nil, err
	}
	return lc.WatchIPNBus(ctx, ipn.NotifyInitialState|ipn.NotifyInitialStatus)
}

func (b *tsnetBackend) Status(ctx context.Context) (*ipnstate.Status, error) {
	lc, err := b.localClient()
	if err != nil {
		return nil, err
	}
	return lc.Status(ctx)
}

func (b *tsnetBackend) Logout(ctx context.Context) error {
	lc, err := b.localClient()
	if err != nil {
		return err
	}
	return lc.Logout(ctx)
}

// ValidateConfig checks and normalizes a Config.
func ValidateConfig(in Config) (Config, error) {
	cfg := in
	cfg.ControlURL = strings.TrimSpace(cfg.ControlURL)
	cfg.Hostname = strings.TrimSpace(cfg.Hostname)
	cfg.StateDir = strings.TrimSpace(cfg.StateDir)
	cfg.AuthKey = strings.TrimSpace(cfg.AuthKey)

	if cfg.ControlURL == "" {
		return Config{}, errors.New("control_url is required")
	}
	u, err := url.Parse(cfg.ControlURL)
	if err != nil {
		return Config{}, fmt.Errorf("invalid control_url: %w", err)
	}
	if u.User != nil {
		return Config{}, errors.New("control_url must not contain credentials")
	}
	host := u.Hostname()
	if host == "" {
		return Config{}, errors.New("control_url must include a host")
	}
	switch strings.ToLower(u.Scheme) {
	case "https":
		// Always allowed.
	case "http":
		if !isLocalOrLANHost(host) {
			return Config{}, errors.New("control_url must use https:// (http:// is only allowed for localhost or private LAN addresses)")
		}
	default:
		return Config{}, fmt.Errorf("control_url scheme %q is not supported (use https://)", u.Scheme)
	}
	if u.RawQuery != "" || u.Fragment != "" {
		return Config{}, errors.New("control_url must not contain query parameters or fragments")
	}
	cfg.ControlURL = strings.TrimRight(cfg.ControlURL, "/")

	if cfg.StateDir == "" {
		return Config{}, errors.New("state_dir is required")
	}
	cleanDir, err := validateStateDir(cfg.StateDir, false)
	if err != nil {
		return Config{}, err
	}
	cfg.StateDir = cleanDir

	if cfg.Hostname == "" {
		cfg.Hostname = defaultHostname
	}
	return cfg, nil
}

func isLocalOrLANHost(host string) bool {
	h := strings.ToLower(strings.TrimSuffix(host, "."))
	if h == "" {
		return false
	}
	if h == "localhost" ||
		(strings.HasSuffix(h, ".localhost") && len(h) > len(".localhost")) ||
		(strings.HasSuffix(h, ".local") && len(h) > len(".local")) ||
		(strings.HasSuffix(h, ".home.arpa") && len(h) > len(".home.arpa")) {
		return true
	}
	addr, err := netip.ParseAddr(h)
	if err != nil {
		return false
	}
	addr = addr.Unmap()
	if addr.IsLoopback() || addr.IsPrivate() {
		return true
	}
	return isTailnetIP(addr)
}

func isTailnetIP(addr netip.Addr) bool {
	addr = addr.Unmap()
	if addr.Is4() {
		b := addr.As4()
		return b[0] == 100 && (b[1]&0b1100_0000) == 64
	}
	if addr.Is6() {
		b := addr.As16()
		return b[0] == 0xfd && b[1] == 0x7a && b[2] == 0x11 && b[3] == 0x5c && b[4] == 0xa1 && b[5] == 0xe0
	}
	return false
}

func isRootPath(p string) bool {
	if p == "" || p == "." || p == ".." {
		return true
	}
	vol := filepath.VolumeName(p)
	rest := strings.TrimPrefix(p, vol)
	return rest == "" || rest == string(filepath.Separator) || rest == "/"
}

func isForbiddenStateDir(p string) bool {
	clean := filepath.Clean(p)
	if isRootPath(clean) {
		return true
	}
	if home, err := os.UserHomeDir(); err == nil && home != "" {
		if pathsEqual(clean, filepath.Clean(home)) {
			return true
		}
		if resolvedHome, err := filepath.EvalSymlinks(home); err == nil && resolvedHome != "" {
			if pathsEqual(clean, filepath.Clean(resolvedHome)) {
				return true
			}
		}
	}
	norm := strings.ToLower(filepath.ToSlash(clean))
	norm = strings.TrimRight(norm, "/")
	// Top-level Unix system directories (and macOS /private equivalents).
	switch norm {
	case "/etc", "/usr", "/var", "/tmp", "/bin", "/sbin", "/lib", "/lib64",
		"/opt", "/root", "/home", "/users", "/system", "/library", "/applications",
		"/dev", "/proc", "/sys", "/run", "/boot", "/mnt", "/media", "/srv",
		"/private", "/private/etc", "/private/tmp", "/private/var":
		return true
	}
	// Top-level Windows system directories (e.g. c:/users, c:/windows).
	if len(norm) >= 2 && norm[1] == ':' {
		rest := norm[2:]
		switch rest {
		case "", "/users", "/windows", "/program files", "/program files (x86)", "/programdata", "/temp":
			return true
		}
	}
	return false
}

func pathsEqual(a, b string) bool {
	if a == b {
		return true
	}
	// Handle case-insensitive Windows drive paths cleanly.
	if filepath.VolumeName(a) != "" || filepath.VolumeName(b) != "" {
		return strings.EqualFold(filepath.ToSlash(a), filepath.ToSlash(b))
	}
	return false
}

// resolveWithExistingAncestor resolves symlinks in the deepest existing ancestor
// of clean and rejoins any non-existent trailing path components.
func resolveWithExistingAncestor(clean string) (string, error) {
	cur := clean
	var tail []string
	for {
		resolved, err := filepath.EvalSymlinks(cur)
		if err == nil {
			for i := len(tail) - 1; i >= 0; i-- {
				resolved = filepath.Join(resolved, tail[i])
			}
			return filepath.Clean(resolved), nil
		}
		if !os.IsNotExist(err) {
			return "", err
		}
		parent := filepath.Dir(cur)
		if parent == cur {
			return clean, nil
		}
		tail = append(tail, filepath.Base(cur))
		cur = parent
	}
}

// validateStateDir verifies that raw is an absolute, non-symlink, non-system
// state directory safe for storing or cleaning Headscale state files.
func validateStateDir(raw string, mustExist bool) (string, error) {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return "", errors.New("state_dir is required")
	}
	if !filepath.IsAbs(raw) {
		return "", errors.New("state_dir must be an absolute path")
	}
	clean := filepath.Clean(raw)
	if isForbiddenStateDir(clean) {
		return "", fmt.Errorf("state_dir %q is a forbidden system or home directory", clean)
	}

	info, err := os.Lstat(clean)
	if err == nil {
		if info.Mode()&os.ModeSymlink != 0 {
			return "", errors.New("state_dir must not be a symlink")
		}
		if !info.IsDir() {
			return "", errors.New("state_dir must be a directory")
		}
	} else if !os.IsNotExist(err) {
		return "", fmt.Errorf("stat state_dir: %w", err)
	} else if mustExist {
		return "", err
	}

	// Resolve symlinks in existing ancestors and re-check against forbidden paths.
	canonical, err := resolveWithExistingAncestor(clean)
	if err != nil {
		return "", fmt.Errorf("resolve state_dir: %w", err)
	}
	if isForbiddenStateDir(canonical) {
		return "", fmt.Errorf("state_dir %q resolves to a forbidden system or home directory", clean)
	}
	return clean, nil
}

var (
	reTSKey   = regexp.MustCompile(`tskey-[A-Za-z0-9_-]+`)
	reBearer  = regexp.MustCompile(`(?i)\bBearer\s+[A-Za-z0-9._~+/=-]+`)
	reAuthKV  = regexp.MustCompile(`(?i)\b(auth_?key|token|secret)\s*([=:])\s*([^\s,&"']+)`)
)

// logRing is a bounded thread-safe ring buffer of sanitized log lines with a drain cursor.
type logRing struct {
	mu       sync.Mutex
	capacity int
	lines    []string
	secrets  []string
}

func newLogRing(capacity int) *logRing {
	if capacity <= 0 {
		capacity = defaultLogCapacity
	}
	return &logRing{
		capacity: capacity,
		lines:    make([]string, 0, capacity),
	}
}

func (r *logRing) addSecret(secret string) {
	secret = strings.TrimSpace(secret)
	if len(secret) < 4 {
		return
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, existing := range r.secrets {
		if existing == secret {
			return
		}
	}
	r.secrets = append(r.secrets, secret)
}

func (r *logRing) sanitizeLocked(msg string) string {
	s := strings.TrimSpace(msg)
	for _, sec := range r.secrets {
		if sec != "" {
			s = strings.ReplaceAll(s, sec, "[REDACTED]")
		}
	}
	s = reTSKey.ReplaceAllString(s, "tskey-[REDACTED]")
	s = reBearer.ReplaceAllString(s, "Bearer [REDACTED]")
	s = reAuthKV.ReplaceAllString(s, "$1$2[REDACTED]")
	return s
}

func (r *logRing) Appendf(format string, args ...any) {
	raw := fmt.Sprintf(format, args...)
	r.mu.Lock()
	defer r.mu.Unlock()
	sanitized := r.sanitizeLocked(raw)
	if sanitized == "" {
		return
	}
	line := time.Now().UTC().Format("15:04:05") + " " + sanitized
	if len(r.lines) >= r.capacity {
		copy(r.lines, r.lines[1:])
		r.lines[len(r.lines)-1] = line
	} else {
		r.lines = append(r.lines, line)
	}
}

func (r *logRing) Drain() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	if len(r.lines) == 0 {
		return []string{}
	}
	out := make([]string, len(r.lines))
	copy(out, r.lines)
	r.lines = r.lines[:0]
	return out
}

type session struct {
	id        uint64
	cfg       Config
	backend   Backend
	ctx       context.Context
	cancel    context.CancelFunc
	startDone chan struct{}
	done      chan struct{}
	started   atomic.Bool
}

// Bridge manages a single embedded Headscale tsnet instance and its loopback relays.
type Bridge struct {
	lifecycleMu  sync.Mutex // serializes Start, Stop, and Logout transitions
	mu           sync.Mutex // short-lived lock for Status, sess pointer, and activeDialer
	factory      backendFactory
	logs         *logRing
	sess         *session
	nextSessID   uint64
	status       Status
	lastStateDir string

	relaysMu    sync.Mutex
	nextRelayID uint64
	relays      map[uint64]*relayHandle
	testDialer  Dialer // optional override for deterministic relay tests
}

func NewBridge() *Bridge {
	return newBridgeWithFactory(newTSNetBackend)
}

func newBridgeWithFactory(factory backendFactory) *Bridge {
	return &Bridge{
		factory: factory,
		logs:    newLogRing(defaultLogCapacity),
		status:  Status{State: StateStopped},
		relays:  make(map[uint64]*relayHandle),
	}
}

// Start validates config and starts the tsnet client asynchronously.
func (b *Bridge) Start(raw Config) error {
	cfg, err := ValidateConfig(raw)
	if err != nil {
		return err
	}
	if cfg.AuthKey != "" {
		b.logs.addSecret(cfg.AuthKey)
	}

	b.lifecycleMu.Lock()
	defer b.lifecycleMu.Unlock()

	b.mu.Lock()
	if b.sess != nil {
		same := b.sess.cfg == cfg
		state := b.status.State
		if same && state != StateStopped && state != StateError {
			b.mu.Unlock()
			return nil
		}
		old := b.sess
		b.sess = nil
		b.mu.Unlock()
		b.shutdownSession(old)
		b.mu.Lock()
	}

	b.nextSessID++
	sessID := b.nextSessID
	ctx, cancel := context.WithCancel(context.Background())
	backend := b.factory(cfg, b.logs.Appendf)
	sess := &session{
		id:        sessID,
		cfg:       cfg,
		backend:   backend,
		ctx:       ctx,
		cancel:    cancel,
		startDone: make(chan struct{}),
		done:      make(chan struct{}),
	}
	b.sess = sess
	b.lastStateDir = cfg.StateDir
	b.status = Status{
		State:      StateStarting,
		ControlURL: cfg.ControlURL,
		Hostname:   cfg.Hostname,
	}
	b.mu.Unlock()

	b.logs.Appendf("starting embedded headscale client for %s (hostname=%s)", cfg.ControlURL, cfg.Hostname)
	go b.runSession(sess)
	return nil
}

func (b *Bridge) runSession(sess *session) {
	defer close(sess.done)

	startErr := sess.backend.Start()
	if startErr == nil {
		sess.started.Store(true)
	}
	close(sess.startDone)

	if startErr != nil {
		b.setSessionError(sess.id, fmt.Sprintf("start failed: %v", startErr))
		return
	}

	// If cancelled during Start, exit cleanly without opening a watcher.
	if sess.ctx.Err() != nil {
		return
	}

	watcher, err := sess.backend.Watch(sess.ctx)
	if err != nil {
		if sess.ctx.Err() == nil {
			b.setSessionError(sess.id, fmt.Sprintf("watch IPN bus failed: %v", err))
		}
		return
	}
	defer watcher.Close()

	// Also close watcher promptly when context is cancelled.
	watchDone := make(chan struct{})
	defer close(watchDone)
	go func() {
		select {
		case <-sess.ctx.Done():
			_ = watcher.Close()
		case <-watchDone:
		}
	}()

	for {
		n, err := watcher.Next()
		if err != nil {
			if sess.ctx.Err() == nil {
				b.setSessionError(sess.id, fmt.Sprintf("IPN bus closed: %v", err))
			}
			return
		}
		b.handleNotify(sess, n)
	}
}

func (b *Bridge) handleNotify(sess *session, n ipn.Notify) {
	refreshStatus := false

	b.mu.Lock()
	if b.sess != sess {
		b.mu.Unlock()
		return
	}

	if n.BrowseToURL != nil && *n.BrowseToURL != "" {
		b.status.BrowseToURL = *n.BrowseToURL
		b.logs.Appendf("headscale login required: open browser URL")
		refreshStatus = true
	}

	if n.ErrMessage != nil && *n.ErrMessage != "" {
		b.status.LastError = *n.ErrMessage
		b.logs.Appendf("headscale error: %s", *n.ErrMessage)
	}

	if n.State != nil {
		prev := b.status.State
		switch *n.State {
		case ipn.Stopped:
			b.status.State = StateStopped
		case ipn.NoState:
			b.status.State = StateStarting
		case ipn.Starting:
			b.status.State = StateConnecting
		case ipn.NeedsLogin:
			b.status.State = StateNeedsLogin
		case ipn.NeedsMachineAuth:
			b.status.State = StateNeedsLogin
			b.status.LastError = "machine authorization required by Headscale admin"
		case ipn.Running:
			b.status.State = StateRunning
			b.status.BrowseToURL = ""
			b.status.LastError = ""
		case ipn.InUseOtherUser:
			b.status.State = StateError
			b.status.LastError = "tailscale state in use by another user"
		}
		if b.status.State != prev {
			b.logs.Appendf("state changed: %s -> %s", prev, b.status.State)
		}
		refreshStatus = true
	}

	if n.SelfChange != nil || n.LoginFinished != nil {
		refreshStatus = true
	}
	b.mu.Unlock()

	if n.InitialStatus != nil {
		b.applyIPNStatus(sess, n.InitialStatus)
	}

	if !refreshStatus || sess.ctx.Err() != nil {
		return
	}

	statusCtx, cancel := context.WithTimeout(sess.ctx, 2*time.Second)
	st, err := sess.backend.Status(statusCtx)
	cancel()
	if err != nil || st == nil {
		return
	}

	b.applyIPNStatus(sess, st)
}

func (b *Bridge) applyIPNStatus(sess *session, st *ipnstate.Status) {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.sess != sess {
		return
	}

	var ipv4, ipv6 string
	for _, ip := range st.TailscaleIPs {
		ip = ip.Unmap()
		if ip.Is4() && ipv4 == "" {
			ipv4 = ip.String()
		} else if ip.Is6() && ipv6 == "" {
			ipv6 = ip.String()
		}
	}
	b.status.IPv4 = ipv4
	b.status.IPv6 = ipv6

	if st.Self != nil {
		b.status.MagicDNSName = strings.TrimSuffix(st.Self.DNSName, ".")
		b.status.DERPRegion = st.Self.Relay
	}
	if st.CurrentTailnet != nil {
		b.status.TailnetName = st.CurrentTailnet.Name
	}
	if b.status.State == StateNeedsLogin && b.status.BrowseToURL == "" && st.AuthURL != "" {
		b.status.BrowseToURL = st.AuthURL
	}
}

func (b *Bridge) setSessionError(sessID uint64, msg string) {
	b.mu.Lock()
	if b.sess != nil && b.sess.id == sessID {
		b.status.State = StateError
		b.status.LastError = msg
	}
	b.mu.Unlock()
	b.logs.Appendf("error: %s", msg)
}

func (b *Bridge) shutdownSession(sess *session) {
	if sess == nil {
		return
	}
	// Close all relays first so nothing holds open dials on the server.
	b.CloseAllRelays()

	// Signal cancellation and wait for Start() to finish before Close(),
	// obeying tsnet.Server's contract ("must not be called before or concurrently with Start").
	sess.cancel()
	<-sess.startDone
	if sess.started.Load() {
		if err := sess.backend.Close(); err != nil {
			b.logs.Appendf("close backend: %v", err)
		}
	}
	<-sess.done
}

// Stop closes all active relays and stops the tsnet server.
func (b *Bridge) Stop() error {
	b.lifecycleMu.Lock()
	defer b.lifecycleMu.Unlock()

	b.mu.Lock()
	sess := b.sess
	b.sess = nil
	b.status = Status{State: StateStopped}
	b.mu.Unlock()

	if sess != nil {
		b.logs.Appendf("stopping embedded headscale client")
		b.shutdownSession(sess)
	} else {
		b.CloseAllRelays()
	}
	return nil
}

// Logout logs out the node (best-effort with short timeout), stops the server,
// and removes state files inside the configured state_dir safely.
func (b *Bridge) Logout() error {
	b.lifecycleMu.Lock()
	defer b.lifecycleMu.Unlock()

	b.mu.Lock()
	sess := b.sess
	stateDir := b.lastStateDir
	if sess != nil {
		stateDir = sess.cfg.StateDir
	}
	b.sess = nil
	b.status = Status{State: StateStopped}
	b.mu.Unlock()

	b.logs.Appendf("logging out embedded headscale client")
	b.CloseAllRelays()

	if sess != nil {
		<-sess.startDone
		if sess.started.Load() {
			logoutCtx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
			if err := sess.backend.Logout(logoutCtx); err != nil {
				b.logs.Appendf("best-effort logout returned: %v", err)
			}
			cancel()
		}
		sess.cancel()
		if sess.started.Load() {
			if err := sess.backend.Close(); err != nil {
				b.logs.Appendf("close backend after logout: %v", err)
			}
		}
		<-sess.done
	}

	if err := cleanStateDir(stateDir); err != nil {
		b.logs.Appendf("state cleanup failed: %v", err)
		return err
	}
	return nil
}

// cleanStateDir removes files ONLY inside the configured state_dir (rejecting
// relative paths, symlinks, root, $HOME, and top-level system directories).
func cleanStateDir(stateDir string) error {
	stateDir = strings.TrimSpace(stateDir)
	if stateDir == "" {
		return nil
	}
	clean, err := validateStateDir(stateDir, true)
	if err != nil {
		if os.IsNotExist(err) {
			return nil
		}
		return err
	}
	entries, err := os.ReadDir(clean)
	if err != nil {
		if os.IsNotExist(err) {
			return nil
		}
		return fmt.Errorf("read state_dir: %w", err)
	}
	var firstErr error
	for _, entry := range entries {
		target := filepath.Join(clean, entry.Name())
		// Double-check containment inside clean.
		rel, relErr := filepath.Rel(clean, target)
		if relErr != nil || rel == "." || strings.HasPrefix(rel, "..") {
			continue
		}
		if err := os.RemoveAll(target); err != nil && firstErr == nil {
			firstErr = err
		}
	}
	return firstErr
}

// Status returns a snapshot of the current bridge status.
func (b *Bridge) Status() Status {
	b.mu.Lock()
	st := b.status
	b.mu.Unlock()

	b.relaysMu.Lock()
	st.ActiveRelays = len(b.relays)
	b.relaysMu.Unlock()
	return st
}

// DrainLogs returns all buffered sanitized log lines since the previous drain.
func (b *Bridge) DrainLogs() []string {
	return b.logs.Drain()
}

func (b *Bridge) activeDialer() (Dialer, error) {
	b.relaysMu.Lock()
	td := b.testDialer
	b.relaysMu.Unlock()
	if td != nil {
		return td, nil
	}

	b.mu.Lock()
	defer b.mu.Unlock()
	if b.sess == nil || b.status.State != StateRunning {
		return nil, fmt.Errorf("embedded headscale client is not running (state=%s)", b.status.State)
	}
	return b.sess.backend, nil
}

func marshalJSON(v any) string {
	data, err := json.Marshal(v)
	if err != nil {
		return `{"ok":false,"error":"json marshal failed"}`
	}
	return string(data)
}
