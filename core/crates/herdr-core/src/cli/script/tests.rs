use super::*;
use serde_json::json;
use std::cell::RefCell;

/// Answers every call with `{method, params}` (or the error it was given) and
/// hands out subscriptions fed from `events`.
#[derive(Default)]
struct Stub {
    calls: RefCell<Vec<(String, Value)>>,
    fail: Option<RpcError>,
    events: RefCell<Vec<Value>>,
    /// Kept open, so an empty stream waits instead of ending.
    senders: RefCell<Vec<mpsc::Sender<Value>>>,
    /// Sends non-matching events without end, from a thread.
    spam: bool,
}

impl Api for Stub {
    fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.calls.borrow_mut().push((method.into(), params.clone()));
        match &self.fail {
            Some(e) => Err(e.clone()),
            None => Ok(json!({"method": method, "params": params})),
        }
    }
    fn subscribe(&self, params: Value) -> Result<(Sub, Value), RpcError> {
        let (tx, rx) = mpsc::channel();
        for e in self.events.borrow_mut().drain(..) {
            tx.send(json!({"jsonrpc": "2.0", "method": "event", "params": e})).unwrap();
        }
        if self.spam {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let e = json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "title", "terminal": "t1", "data": {}}});
                while tx.send(e.clone()).is_ok() {}
            });
        }
        self.senders.borrow_mut().push(tx);
        Ok((Sub::new(rx, None), json!({"seq": 0, "terminals": [], "asked": params})))
    }
}

fn lua_with(stub: Rc<Stub>) -> Lua {
    lua_and_runner(stub).0
}

fn lua_and_runner(stub: Rc<Stub>) -> (Lua, Function) {
    let lua = Lua::new();
    let (hc, runner) = load(&lua, Some("box".into()), stub).unwrap();
    for name in crate::platform::CLI_NAMES {
        lua.globals().set(name, hc.clone()).unwrap();
    }
    (lua, runner)
}

fn eval(lua: &Lua, code: &str) -> Value {
    let v: LuaValue = lua.load(code).eval().unwrap();
    from_lua(lua, &v, 0).unwrap()
}

#[test]
fn json_goes_to_lua_and_back_unchanged_arrays_maps_and_null_included() {
    let lua = lua_with(Rc::default());
    let doc = json!({"argv": [], "labels": {}, "n": 3, "half": 0.5, "nested": [1, [null, "x"], {"k": null}],
        "ok": true, "s": "é"});
    let back = from_lua(&lua, &to_lua(&lua, &doc).unwrap(), 0).unwrap();
    assert_eq!(back, doc);
}

#[test]
fn lua_tables_become_the_json_a_reader_expects() {
    let lua = lua_with(Rc::default());
    assert_eq!(eval(&lua, "return {1, 2, 3}"), json!([1, 2, 3]));
    assert_eq!(eval(&lua, "return {}"), json!({}), "an unmarked empty table is an object");
    assert_eq!(eval(&lua, "return rgn.array()"), json!([]));
    assert_eq!(eval(&lua, "return {a = rgn.null, b = {rgn.null}}"), json!({"a": null, "b": [null]}));
    assert_eq!(eval(&lua, "return {[1] = 'x', [3] = 'y'}"), json!({"1": "x", "3": "y"}), "a sparse table is a map");
    assert_eq!(eval(&lua, "return {cols = 160 / 2, f = 1.5}"), json!({"cols": 80, "f": 1.5}));
    let fun: LuaValue = lua.load("return {f = print}").eval().unwrap();
    assert!(from_lua(&lua, &fun, 0).is_err(), "a function is not data");
    let cycle: LuaValue = lua.load("local t = {} t.t = t return t").eval().unwrap();
    assert!(from_lua(&lua, &cycle, 0).is_err(), "a table holding itself is an error, not a hang");
}

#[test]
fn every_method_has_a_wrapper_and_every_wrapper_names_a_method() {
    let stub = Rc::new(Stub::default());
    let lua = lua_with(stub.clone());
    for name in crate::api::METHOD_NAMES.iter().filter(|m| **m != "events.subscribe") {
        let path = name.replace('.', "\"][\"");
        let got = eval(&lua, &format!("return rgn[\"{path}\"]({{x = 1}})"));
        assert_eq!(got["method"], *name);
    }
    for (alias, method) in ALIASES {
        assert!(crate::api::METHOD_NAMES.contains(method), "alias {alias} names unknown method {method}");
        assert_eq!(eval(&lua, &format!("return rgn.{alias}()"))["method"], *method);
    }
    let names: Vec<String> = stub.calls.borrow().iter().map(|(m, _)| m.clone()).collect();
    assert_eq!(names.len(), crate::api::METHOD_NAMES.len() - 1 + ALIASES.len());
}

#[test]
fn a_core_error_is_a_lua_error_with_its_kind() {
    let stub = Rc::new(Stub {
        fail: Some(RpcError::new("not_found", "t9 was removed", "see `rgn ls --all`")),
        ..Default::default()
    });
    let (lua, runner) = lua_and_runner(stub);
    let caught =
        eval(&lua, "local ok, e = pcall(rgn.get, {terminal = 't9'}) return {ok, e.kind, e.message, tostring(e)}");
    assert_eq!(caught, json!([false, "not_found", "t9 was removed", "not_found: t9 was removed (see `rgn ls --all`)"]));
    // Uncaught, the runner hands the kind back (it becomes rgn's exit code).
    let main = lua.load("rgn.kill{terminal = 't9'}").into_function().unwrap();
    let out: (Option<String>, Option<String>, Option<String>) = runner.call(main).unwrap();
    assert_eq!(out.0.as_deref(), Some("not_found"));
    let main = lua.load("error('boom')").set_name("=s").into_function().unwrap();
    let out: (Option<String>, Option<String>, Option<String>) = runner.call(main).unwrap();
    assert_eq!(out.0.as_deref(), Some("script"));
    assert!(out.1.unwrap().starts_with("s:1: boom"));
}

#[test]
fn events_match_by_kind_and_by_any_field_of_the_event_or_its_data() {
    let lua = lua_with(Rc::default());
    let e = "{kind = 'labels', type = 'labels', terminal = 't3', data = {labels = {stage = 'done', x = '1'}}}";
    let check = |filter: &str| eval(&lua, &format!("return rgn.match({filter}, {e})"));
    assert_eq!(check("{kind = 'labels', terminal = 't3'}"), json!(true));
    assert_eq!(check("{labels = {stage = 'done'}}"), json!(true), "a table matches a subset");
    assert_eq!(check("{labels = {stage = 'other'}}"), json!(false));
    assert_eq!(check("{kind = 'finished'}"), json!(false));
    assert_eq!(check("{terminal = function(t) return t:match('^t') end}"), json!(true));
    assert_eq!(check("function(e) return e.data.labels.x == '1' end"), json!(true));
    assert_eq!(check("nil"), json!(true));
}

#[test]
fn a_stream_skips_what_does_not_match_and_times_out_on_nothing() {
    let stub = Rc::new(Stub::default());
    stub.events.borrow_mut().extend([
        json!({"type": "title", "terminal": "t1", "data": {"title": "a"}}),
        json!({"type": "finished", "terminal": "t2", "data": {"exit_code": 1}}),
        json!({"type": "finished", "terminal": "t1", "data": {"exit_code": 7}}),
    ]);
    let lua = lua_with(stub);
    let got = eval(
        &lua,
        "local s = rgn.events{kind = 'finished'}
         local e = s:wait({terminal = 't1'}, 5)
         local none, why = s:next(0.01)
         return {e.data.exit_code, e.kind, none == nil, why, s.snapshot.asked.terminal == nil}",
    );
    assert_eq!(got, json!([7, "finished", true, "timeout", true]));
    let narrowed = eval(&lua, "return rgn.events{terminal = 't4'}.snapshot.asked");
    assert_eq!(narrowed, json!({"terminal": "t4"}), "a terminal narrows the subscription in the core");
}

#[test]
fn calls_get_the_machine_and_caller_the_cli_would_add() {
    let accepts = accepts();
    let me = || "ppid:1".to_string();
    let run = prepare(&accepts, "terminal.run", json!({"argv": ["true"]}), Some("box"), &me);
    assert_eq!((run["on"].clone(), run["caller"].clone(), run.get("cwd")), (json!("box"), json!("ppid:1"), None));
    let named = prepare(&accepts, "terminal.run", json!({"on": "other"}), Some("box"), &me);
    assert_eq!(named["on"], "other", "the script's own choice wins");
    let here = prepare(&accepts, "machine.exec", json!({"cwd": "sub"}), None, &me);
    assert!(here["cwd"].as_str().unwrap().ends_with("/sub") && here["cwd"].as_str().unwrap().starts_with('/'));
    let list = prepare(&accepts, "terminal.list", json!({}), Some("box"), &me);
    assert_eq!(list, json!({}), "a method without a machine gets none");
}

#[test]
fn a_shebang_line_is_a_comment_and_keeps_line_numbers() {
    assert_eq!(without_shebang("#!/usr/bin/env -S rgn script\nprint(1)"), "\nprint(1)");
    assert_eq!(without_shebang("print(1)"), "print(1)");
}

#[test]
fn a_wait_ends_at_its_deadline_while_unmatched_events_keep_coming() {
    let lua = lua_with(Rc::new(Stub { spam: true, ..Default::default() }));
    // A regression loops forever: stop it after a few seconds instead of hanging the suite.
    let started = Instant::now();
    lua.set_hook(mlua::HookTriggers::new().every_nth_instruction(1000), move |_, _| {
        if started.elapsed() > Duration::from_secs(5) {
            return Err(mlua::Error::runtime("still waiting past its deadline"));
        }
        Ok(mlua::VmState::Continue)
    })
    .unwrap();
    let got = eval(
        &lua,
        "local s = rgn.events{} local e, why = s:wait({kind = 'finished'}, 0.2) s:close() return {e == nil, why}",
    );
    assert_eq!(got, json!([true, "timeout"]));
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}

#[test]
fn falling_behind_reaches_a_stream_whatever_it_selects() {
    let stub = Rc::new(Stub::default());
    let lua = lua_with(stub.clone());
    // `missed` is its own notification, about no terminal: it must pass a terminal filter.
    let (tx, rx) = mpsc::channel();
    tx.send(json!({"jsonrpc": "2.0", "method": "missed", "params": {"seq": 9, "terminals": []}})).unwrap();
    tx.send(json!({"jsonrpc": "2.0", "method": "missed", "params": {"seq": 10, "terminals": []}})).unwrap();
    stub.senders.borrow_mut().push(tx);
    lua.globals().set("sub", lua.create_userdata(Sub::new(rx, None)).unwrap()).unwrap();
    let got = eval(
        &lua,
        "local s = setmetatable({sub = sub, filter = {terminal = 't1'}}, getmetatable(rgn.events{}))
         local first = s:next(1)
         local none, why, missed = s:wait({kind = 'finished'}, 1)
         return {first.kind, first.data.seq, none == nil, why, missed.data.seq}",
    );
    assert_eq!(got, json!(["missed", 9, true, "missed", 10]));
}

#[test]
fn sleep_rejects_non_finite_and_out_of_range_durations() {
    let lua = lua_with(Rc::new(Stub::default()));
    let got = eval(
        &lua,
        "local out = {}
         for _, v in ipairs({math.huge, 1e30, 0/0}) do
             local ok, err = pcall(rgn.sleep, v)
             out[#out + 1] = {ok, tostring(err):find('out of range') ~= nil}
         end
         return out",
    );
    assert_eq!(got, json!([[false, true], [false, true], [false, true]]));
}

#[test]
fn wait_event_reports_missed_instead_of_returning_it_as_a_match() {
    let stub = Rc::new(Stub::default());
    let lua = lua_with(stub.clone());
    let got = eval(
        &lua,
        "local orig = rgn.events
         rgn.events = function(filter)
             local s = orig(filter)
             s.sub = sub
             return s
         end
         return true",
    );
    assert_eq!(got, json!(true));
    let (tx, rx) = mpsc::channel();
    tx.send(json!({"jsonrpc": "2.0", "method": "missed", "params": {"seq": 42, "terminals": []}})).unwrap();
    stub.senders.borrow_mut().push(tx);
    lua.globals().set("sub", lua.create_userdata(Sub::new(rx, None)).unwrap()).unwrap();
    let got = eval(
        &lua,
        "local ev, why, missed = rgn.wait_event({kind = 'finished'}, 1)
         return {ev == nil, why, missed.data.seq}",
    );
    assert_eq!(got, json!([true, "missed", 42]));
}
