//! hc script: Lua over the API, with real terminals and the live event stream.

#![cfg(unix)]

mod common;

use common::*;
use std::io::{BufRead, BufReader};
use std::process::Stdio;

fn lua(s: &Session, body: &str) -> String {
    let path = s.root.join("script.lua");
    std::fs::write(&path, body).unwrap();
    path.display().to_string()
}

#[test]
fn a_script_runs_a_terminal_waits_for_it_to_finish_and_prints_its_exit_code() {
    let s = Session::new();
    let file = lua(
        &s,
        "#!/usr/bin/env -S hc script\n\
         local finished = hc.events{kind = 'finished'}\n\
         local t = hc.run{argv = {'sh', '-c', 'sleep 0.2; exit ' .. arg[1]}}\n\
         local e = assert(finished:wait({terminal = t.address}, 20))\n\
         print(e.data.exit_code)\n",
    );
    let out = s.hc(&["script", &file, "7"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "7\n");
}

#[test]
fn a_script_waits_for_the_labels_event_it_asked_for() {
    let s = Session::new();
    let file = lua(
        &s,
        "local t = hc.run{argv = {'sleep', '30'}}\n\
         local labels = hc.events{terminal = t.address}\n\
         print(t.address) io.stdout:flush()\n\
         local e = assert(labels:wait({kind = 'labels', labels = {stage = 'done'}}, 20))\n\
         print(e.terminal, e.data.labels.stage)\n\
         hc.kill{terminal = t.address}\n",
    );
    let mut child = s.cmd().args(["script", &file]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let address = lines.next().unwrap().unwrap();
    // One that does not match first: the script must keep waiting.
    s.json(&["label", &address, "stage=other"]);
    s.json(&["label", &address, "stage=done"]);
    assert_eq!(lines.next().unwrap().unwrap(), format!("{address}\tdone"));
    assert!(child.wait().unwrap().success());
}

#[test]
fn a_core_error_is_a_lua_error_and_uncaught_it_is_hcs_error() {
    let s = Session::new();
    let caught = s.hc(&["script", "-e", "local ok, e = pcall(hc.get, {terminal = 't99'}) print(ok, e.kind)"]);
    assert_eq!(String::from_utf8_lossy(&caught.stdout), "false\tnot_found\n");
    let (code, err) = s.err(&["script", "-e", "hc.get{terminal = 't99'}"]);
    assert_eq!((code, err["error"]["kind"].as_str()), (3, Some("not_found")), "not_found's exit code, as hc get");
    let (code, err) = s.err(&["script", "-e", "error('boom')"]);
    assert_eq!((code, err["error"]["kind"].as_str()), (1, Some("script")));
    assert!(err["error"]["message"].as_str().unwrap().contains("boom"));
}

#[test]
fn on_sends_calls_that_take_a_machine_to_it() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let out = s.hc(&["script", "--on", "rohan", "-e", "print(hc.run{argv = {'true'}}.address, hc.on)"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(printed.starts_with("rohan/t") && printed.ends_with("\trohan\n"), "{printed}");
}
