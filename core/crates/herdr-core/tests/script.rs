//! rgn script: Lua over the API, with real terminals and the live event stream.

#![cfg(all(unix, feature = "script"))]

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
        "#!/usr/bin/env -S rgn script\n\
         local finished = rgn.events{kind = 'finished'}\n\
         local t = rgn.run{argv = {'sh', '-c', 'sleep 0.2; exit ' .. arg[1]}}\n\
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
        "local t = rgn.run{argv = {'sleep', '30'}}\n\
         local labels = rgn.events{terminal = t.address}\n\
         print(t.address) io.stdout:flush()\n\
         local e = assert(labels:wait({kind = 'labels', labels = {stage = 'done'}}, 20))\n\
         print(e.terminal, e.data.labels.stage)\n\
         rgn.kill{terminal = t.address}\n",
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
    let caught = s.hc(&["script", "-e", "local ok, e = pcall(rgn.get, {terminal = 't99'}) print(ok, e.kind)"]);
    assert_eq!(String::from_utf8_lossy(&caught.stdout), "false\tnot_found\n");
    let (code, err) = s.err(&["script", "-e", "rgn.get{terminal = 't99'}"]);
    assert_eq!((code, err["error"]["kind"].as_str()), (3, Some("not_found")), "not_found's exit code, as rgn get");
    let (code, err) = s.err(&["script", "-e", "error('boom')"]);
    assert_eq!((code, err["error"]["kind"].as_str()), (1, Some("script")));
    assert!(err["error"]["message"].as_str().unwrap().contains("boom"));
}

#[test]
fn a_script_written_before_the_rename_still_calls_hc() {
    let s = Session::new();
    let out = s.hc(&["script", "-e", "print(hc.run{argv = {'true'}}.address:sub(1, 1), rawequal(hc, rgn))"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "t\ttrue\n");
}

#[test]
fn on_sends_calls_that_take_a_machine_to_it() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let out = s.hc(&["script", "--on", "rohan", "-e", "print(rgn.run{argv = {'true'}}.address, rgn.on)"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(printed.starts_with("rohan/t") && printed.ends_with("\trohan\n"), "{printed}");
}

#[test]
fn a_stream_opened_by_terminal_name_hears_that_terminal() {
    let s = Session::new();
    let file = lua(
        &s,
        "local t = rgn.run{argv = {'sleep', '30'}, name = 'web'}\n\
         local named = rgn.events{terminal = 'web'}\n\
         local all = rgn.events{}\n\
         rgn.label{terminal = 'web', labels = {stage = 'done'}}\n\
         local a = assert(named:wait({kind = 'labels'}, 10))\n\
         local b = assert(all:wait({kind = 'labels', terminal = 'web'}, 10))\n\
         print(a.terminal == t.address, b.terminal == t.address)\n\
         rgn.kill{terminal = t.address}\n",
    );
    let out = s.hc(&["script", &file]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "true\ttrue\n");
}

#[test]
fn an_event_subscription_can_select_a_remote_terminal_by_name() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let out = s.hc(&[
        "script",
        "-e",
        r#"
          local t = rgn.run{on = 'rohan', argv = {'sleep', '30'}, name = 'web'}
          local stream = rgn.events{terminal = 'rohan/web', kind = 'labels'}
          rgn.label{terminal = t.address, labels = {stage = 'done'}}
          local event = assert(stream:next(5))
          assert(event.terminal == t.address)
          rgn.kill{terminal = t.address}
        "#,
    ]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn an_invalid_event_timeout_is_a_lua_error() {
    let s = Session::new();
    let out = s.hc(&[
        "script",
        "-e",
        r#"
          local stream = rgn.events{}
          for _, timeout in ipairs({math.huge, 1e30, 0/0}) do
              local ok, err = pcall(stream.next, stream, timeout)
              assert(not ok and tostring(err):match('timeout'))
          end
          stream:close()
        "#,
    ]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[cfg(target_os = "linux")]
#[test]
fn closing_an_idle_stream_ends_its_reader_at_once() {
    let s = Session::new();
    let file = lua(
        &s,
        "local function threads()\n\
           for l in io.lines('/proc/self/status') do\n\
             local n = l:match('^Threads:%s+(%d+)') if n then return tonumber(n) end\n\
           end\n\
         end\n\
         rgn.ls()\n\
         local before = threads()\n\
         for _ = 1, 10 do rgn.events{}:close() end\n\
         local left = 0\n\
         for _ = 1, 40 do left = threads() - before if left <= 0 then break end rgn.sleep(0.05) end\n\
         print(left)\n",
    );
    let out = s.hc(&["script", &file]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "0\n", "readers still alive after close");
}

#[test]
fn a_script_that_stops_reading_falls_behind_in_the_core_not_in_its_own_memory() {
    let s = Session::new();
    let t = run(&s, &["sleep", "60"]);
    let go = s.root.join("go");
    let listener = lua(
        &s,
        &format!(
            "local s = rgn.events{{terminal = '{t}'}}\n\
             print('listening') io.stdout:flush()\n\
             while not io.open('{go}') do rgn.sleep(0.05) end\n\
             local missed = false\n\
             while true do\n\
               local e = s:next(5)\n\
               if e == nil then break end\n\
               if e.kind == 'missed' then missed = true end\n\
             end\n\
             print(missed)\n",
            go = go.display()
        ),
    );
    let mut child = s.cmd().args(["script", &listener]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "listening");
    // Far more events than the core queues for a plain subscriber (1024) plus the socket's buffers.
    let flood = format!("for i = 1, 6000 do rgn.label{{terminal = '{t}', labels = {{i = tostring(i)}}}} end");
    let out = s.hc(&["script", "-e", &flood]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::write(&go, "").unwrap();
    assert_eq!(
        lines.next().unwrap().unwrap(),
        "true",
        "the core should have marked it behind, and the script heard it"
    );
    assert!(child.wait().unwrap().success());
    s.hc(&["kill", &t]);
}
