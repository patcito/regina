package main

/*
#include <stdint.h>
#include <stdlib.h>
*/
import "C"

import (
	"encoding/json"
	"fmt"
	"time"
	"unsafe"
)

var globalBridge = NewBridge()

type apiResult struct {
	OK        bool   `json:"ok"`
	Error     string `json:"error,omitempty"`
	RelayID   uint64 `json:"relay_id,omitempty"`
	LocalAddr string `json:"local_addr,omitempty"`
}

func cJSON(v any) *C.char {
	return C.CString(marshalJSON(v))
}

func cError(msg string) *C.char {
	return cJSON(apiResult{OK: false, Error: msg})
}

func recoverCError(fn string, out **C.char) {
	if r := recover(); r != nil {
		msg := fmt.Sprintf("internal panic in %s: %v", fn, r)
		globalBridge.logs.Appendf("%s", msg)
		*out = cError(msg)
	}
}

func recoverVoid(fn string) {
	if r := recover(); r != nil {
		globalBridge.logs.Appendf("internal panic in %s: %v", fn, r)
	}
}

//export regina_tsnet_start
func regina_tsnet_start(config_json *C.char) (out *C.char) {
	defer recoverCError("regina_tsnet_start", &out)
	if config_json == nil {
		return cError("config_json is null")
	}
	var cfg Config
	if err := json.Unmarshal([]byte(C.GoString(config_json)), &cfg); err != nil {
		return cError("invalid config_json: " + err.Error())
	}
	if err := globalBridge.Start(cfg); err != nil {
		return cError(err.Error())
	}
	return cJSON(apiResult{OK: true})
}

//export regina_tsnet_stop
func regina_tsnet_stop() (out *C.char) {
	defer recoverCError("regina_tsnet_stop", &out)
	if err := globalBridge.Stop(); err != nil {
		return cError(err.Error())
	}
	return cJSON(apiResult{OK: true})
}

//export regina_tsnet_logout
func regina_tsnet_logout() (out *C.char) {
	defer recoverCError("regina_tsnet_logout", &out)
	if err := globalBridge.Logout(); err != nil {
		return cError(err.Error())
	}
	return cJSON(apiResult{OK: true})
}

//export regina_tsnet_status
func regina_tsnet_status() (out *C.char) {
	defer recoverCError("regina_tsnet_status", &out)
	return cJSON(globalBridge.Status())
}

//export regina_tsnet_open_udp_relay
func regina_tsnet_open_udp_relay(remote_addr *C.char, timeout_ms C.int) (out *C.char) {
	defer recoverCError("regina_tsnet_open_udp_relay", &out)
	if remote_addr == nil {
		return cError("remote_addr is null")
	}
	timeout := time.Duration(int(timeout_ms)) * time.Millisecond
	id, localAddr, err := globalBridge.OpenUDPRelay(C.GoString(remote_addr), timeout)
	if err != nil {
		return cError(err.Error())
	}
	return cJSON(apiResult{OK: true, RelayID: id, LocalAddr: localAddr})
}

//export regina_tsnet_open_tcp_relay
func regina_tsnet_open_tcp_relay(remote_addr *C.char, timeout_ms C.int) (out *C.char) {
	defer recoverCError("regina_tsnet_open_tcp_relay", &out)
	if remote_addr == nil {
		return cError("remote_addr is null")
	}
	timeout := time.Duration(int(timeout_ms)) * time.Millisecond
	id, localAddr, err := globalBridge.OpenTCPRelay(C.GoString(remote_addr), timeout)
	if err != nil {
		return cError(err.Error())
	}
	return cJSON(apiResult{OK: true, RelayID: id, LocalAddr: localAddr})
}

//export regina_tsnet_close_relay
func regina_tsnet_close_relay(relay_id C.uint64_t) {
	defer recoverVoid("regina_tsnet_close_relay")
	globalBridge.CloseRelay(uint64(relay_id))
}

//export regina_tsnet_drain_logs
func regina_tsnet_drain_logs() (out *C.char) {
	defer recoverCError("regina_tsnet_drain_logs", &out)
	return cJSON(globalBridge.DrainLogs())
}

//export regina_tsnet_free_string
func regina_tsnet_free_string(ptr *C.char) {
	defer recoverVoid("regina_tsnet_free_string")
	if ptr != nil {
		C.free(unsafe.Pointer(ptr))
	}
}

func main() {}
