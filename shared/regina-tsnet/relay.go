package main

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"strconv"
	"strings"
	"sync"
	"time"
)

const (
	defaultRelayDialTimeout   = 15 * time.Second
	defaultTCPAcceptTimeout   = 30 * time.Second
	maxUDPDatagramBytes       = 65535
)

type relayHandle struct {
	id       uint64
	kind     string
	closeFn  func()
	closeEnd sync.Once
	wg       sync.WaitGroup
}

func (r *relayHandle) Close() {
	r.closeEnd.Do(func() {
		if r.closeFn != nil {
			r.closeFn()
		}
	})
	r.wg.Wait()
}

func validateRemoteAddr(remoteAddr string) (string, error) {
	remoteAddr = strings.TrimSpace(remoteAddr)
	if remoteAddr == "" {
		return "", errors.New("remote_addr is required")
	}
	host, portStr, err := net.SplitHostPort(remoteAddr)
	if err != nil {
		return "", fmt.Errorf("invalid remote_addr %q: %w", remoteAddr, err)
	}
	if strings.TrimSpace(host) == "" {
		return "", errors.New("remote_addr host is empty")
	}
	port, err := strconv.Atoi(portStr)
	if err != nil || port < 1 || port > 65535 {
		return "", fmt.Errorf("invalid remote_addr port %q", portStr)
	}
	return net.JoinHostPort(host, strconv.Itoa(port)), nil
}

// OpenUDPRelay dials remoteAddr over tsnet via UDP and exposes a loopback 127.0.0.1:PORT
// UDP proxy for local callers (such as quinn).
func (b *Bridge) OpenUDPRelay(remoteAddr string, timeout time.Duration) (uint64, string, error) {
	addr, err := validateRemoteAddr(remoteAddr)
	if err != nil {
		return 0, "", err
	}
	dialer, err := b.activeDialer()
	if err != nil {
		return 0, "", err
	}
	if timeout <= 0 {
		timeout = defaultRelayDialTimeout
	}

	dialCtx, cancel := context.WithTimeout(context.Background(), timeout)
	remoteConn, err := dialer.Dial(dialCtx, "udp", addr)
	cancel()
	if err != nil {
		return 0, "", fmt.Errorf("tsnet udp dial %s: %w", addr, err)
	}

	localConn, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 0})
	if err != nil {
		_ = remoteConn.Close()
		return 0, "", fmt.Errorf("listen loopback udp: %w", err)
	}

	closed := make(chan struct{})
	clientReady := make(chan struct{})
	var clientMu sync.Mutex
	var clientAddr *net.UDPAddr
	var readyOnce sync.Once

	handle := &relayHandle{
		kind: "udp",
		closeFn: func() {
			close(closed)
			_ = localConn.Close()
			_ = remoteConn.Close()
		},
	}

	b.relaysMu.Lock()
	b.nextRelayID++
	id := b.nextRelayID
	handle.id = id
	b.relays[id] = handle
	b.relaysMu.Unlock()

	teardown := func() {
		b.removeRelay(id)
		handle.closeEnd.Do(func() {
			if handle.closeFn != nil {
				handle.closeFn()
			}
		})
	}

	// Local -> Remote
	handle.wg.Add(1)
	go func() {
		defer handle.wg.Done()
		buf := make([]byte, maxUDPDatagramBytes)
		for {
			n, src, err := localConn.ReadFromUDP(buf)
			if err != nil {
				teardown()
				return
			}
			if src == nil || !src.IP.IsLoopback() {
				continue
			}

			clientMu.Lock()
			if clientAddr == nil {
				cp := *src
				cp.IP = append(net.IP(nil), src.IP...)
				clientAddr = &cp
				readyOnce.Do(func() { close(clientReady) })
			} else if !src.IP.Equal(clientAddr.IP) || src.Port != clientAddr.Port {
				// Drop spoofed packets from other local ports.
				clientMu.Unlock()
				continue
			}
			clientMu.Unlock()

			if _, err := remoteConn.Write(buf[:n]); err != nil {
				teardown()
				return
			}
		}
	}()

	// Remote -> Local
	handle.wg.Add(1)
	go func() {
		defer handle.wg.Done()
		select {
		case <-clientReady:
		case <-closed:
			return
		}
		clientMu.Lock()
		dst := clientAddr
		clientMu.Unlock()
		if dst == nil {
			return
		}

		buf := make([]byte, maxUDPDatagramBytes)
		for {
			n, err := remoteConn.Read(buf)
			if err != nil {
				teardown()
				return
			}
			if _, err := localConn.WriteToUDP(buf[:n], dst); err != nil {
				teardown()
				return
			}
		}
	}()

	localAddr := localConn.LocalAddr().String()
	b.logs.Appendf("opened udp relay #%d (%s -> %s)", id, localAddr, addr)
	return id, localAddr, nil
}

// OpenTCPRelay binds a loopback 127.0.0.1:PORT TCP listener, accepts a single local
// connection (within timeout), dials remoteAddr over tsnet, and splices bidirectionally.
func (b *Bridge) OpenTCPRelay(remoteAddr string, timeout time.Duration) (uint64, string, error) {
	addr, err := validateRemoteAddr(remoteAddr)
	if err != nil {
		return 0, "", err
	}
	dialer, err := b.activeDialer()
	if err != nil {
		return 0, "", err
	}
	acceptTimeout := timeout
	dialTimeout := timeout
	if acceptTimeout <= 0 {
		acceptTimeout = defaultTCPAcceptTimeout
	}
	if dialTimeout <= 0 {
		dialTimeout = defaultRelayDialTimeout
	}

	ln, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 0})
	if err != nil {
		return 0, "", fmt.Errorf("listen loopback tcp: %w", err)
	}

	relayCtx, relayCancel := context.WithCancel(context.Background())

	var connMu sync.Mutex
	var closed bool
	var localConn *net.TCPConn
	var remoteConn net.Conn

	handle := &relayHandle{
		kind: "tcp",
		closeFn: func() {
			relayCancel()
			_ = ln.Close()
			connMu.Lock()
			closed = true
			lc := localConn
			rc := remoteConn
			connMu.Unlock()
			if lc != nil {
				_ = lc.Close()
			}
			if rc != nil {
				_ = rc.Close()
			}
		},
	}

	b.relaysMu.Lock()
	b.nextRelayID++
	id := b.nextRelayID
	handle.id = id
	b.relays[id] = handle
	b.relaysMu.Unlock()

	handle.wg.Add(1)
	go func() {
		defer handle.wg.Done()
		defer relayCancel()
		defer b.removeRelay(id)

		_ = ln.SetDeadline(time.Now().Add(acceptTimeout))
		lc, err := ln.AcceptTCP()
		_ = ln.Close()
		if err != nil {
			return
		}

		connMu.Lock()
		if closed {
			connMu.Unlock()
			_ = lc.Close()
			return
		}
		localConn = lc
		connMu.Unlock()

		dialCtx, cancel := context.WithTimeout(relayCtx, dialTimeout)
		rc, err := dialer.Dial(dialCtx, "tcp", addr)
		cancel()
		if err != nil {
			_ = lc.Close()
			b.logs.Appendf("tcp relay #%d dial %s failed: %v", id, addr, err)
			return
		}

		connMu.Lock()
		if closed {
			connMu.Unlock()
			_ = rc.Close()
			_ = lc.Close()
			return
		}
		remoteConn = rc
		connMu.Unlock()

		var copyWG sync.WaitGroup
		copyWG.Add(2)

		// Local -> Remote
		go func() {
			defer copyWG.Done()
			_, _ = io.Copy(rc, lc)
			if cw, ok := rc.(interface{ CloseWrite() error }); ok {
				_ = cw.CloseWrite()
			}
		}()

		// Remote -> Local
		go func() {
			defer copyWG.Done()
			_, _ = io.Copy(lc, rc)
			_ = lc.CloseWrite()
		}()

		copyWG.Wait()
		_ = lc.Close()
		_ = rc.Close()
	}()

	localAddr := ln.Addr().String()
	b.logs.Appendf("opened tcp relay #%d (%s -> %s)", id, localAddr, addr)
	return id, localAddr, nil
}

func (b *Bridge) removeRelay(id uint64) {
	b.relaysMu.Lock()
	delete(b.relays, id)
	b.relaysMu.Unlock()
}

// CloseRelay idempotently closes and removes the relay identified by id.
func (b *Bridge) CloseRelay(id uint64) {
	b.relaysMu.Lock()
	h, ok := b.relays[id]
	if ok {
		delete(b.relays, id)
	}
	b.relaysMu.Unlock()

	if ok && h != nil {
		h.Close()
		b.logs.Appendf("closed %s relay #%d", h.kind, id)
	}
}

// CloseAllRelays closes all active relays cleanly.
func (b *Bridge) CloseAllRelays() {
	b.relaysMu.Lock()
	handles := make([]*relayHandle, 0, len(b.relays))
	for id, h := range b.relays {
		handles = append(handles, h)
		delete(b.relays, id)
	}
	b.relaysMu.Unlock()

	for _, h := range handles {
		if h != nil {
			h.Close()
		}
	}
}
