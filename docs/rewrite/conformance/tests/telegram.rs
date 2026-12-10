//! The Telegram bridge (feature `telegram_bridge`, docs/telegram-bridge.md)
//! against a fake Bot API on loopback (`REGINA_TELEGRAM_API_BASE`). Nothing
//! here reaches Telegram, and every token is made up.

use regina_conformance::server::Server;
use regina_conformance::{Plain, hello_params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN_A: &str = "111111:FAKE-token-for-tests-AAAAAAAAAAAAAAAA";
const TOKEN_B: &str = "222222:FAKE-token-for-tests-BBBBBBBBBBBBBBBB";
const BOT_A: i64 = 111111;
const BOT_B: i64 = 222222;
const CHAT: i64 = -100123;
const ME: i64 = 4242;
const STRANGER: i64 = 6666;

// ------------------------------------------------------------ the fake API

#[derive(Debug, Clone)]
struct Call {
    token: String,
    method: String,
    body: Value,
    raw: Vec<u8>,
    at: Instant,
    /// The id a send got (None: refused, or not a send).
    message_id: Option<i64>,
}

#[derive(Default)]
struct Fake {
    calls: Vec<Call>,
    /// Updates waiting per token (each with its update_id).
    updates: HashMap<String, Vec<Value>>,
    next_update: i64,
    next_message: i64,
    /// Answer the next sendMessage with 429.
    throttle_once: bool,
}

type Shared = Arc<Mutex<Fake>>;

fn bot_of(token: &str) -> Option<(i64, &'static str)> {
    match token {
        TOKEN_A => Some((BOT_A, "a_claude_bot")),
        TOKEN_B => Some((BOT_B, "b_codex_bot")),
        _ => None,
    }
}

async fn serve_fake() -> (String, Shared) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let fake: Shared = Arc::new(Mutex::new(Fake { next_update: 1, next_message: 1000, ..Fake::default() }));
    let f = fake.clone();
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = l.accept().await else { return };
            tokio::spawn(handle(s, f.clone()));
        }
    });
    (format!("http://127.0.0.1:{port}"), fake)
}

async fn handle(mut s: tokio::net::TcpStream, fake: Shared) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let (head_end, len) = loop {
        let Ok(n) = s.read(&mut chunk).await else { return };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(e) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..e]).to_lowercase();
            let len = head.lines().find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
            break (e + 4, len);
        }
    };
    while buf.len() < head_end + len {
        let Ok(n) = s.read(&mut chunk).await else { return };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let path = head.split(' ').nth(1).unwrap_or("").to_string();
    let body_raw = buf[head_end..].to_vec();
    let (token, method) = path.strip_prefix("/bot").and_then(|p| p.split_once('/')).map(|(t, m)| (t.to_string(), m.to_string())).unwrap_or_default();
    let body: Value = serde_json::from_slice(&body_raw).unwrap_or(Value::Null);
    let answer = answer(&fake, &token, &method, &body, &body_raw).await;
    let (code, text) = match &answer {
        Ok(v) => (200, json!({"ok": true, "result": v})),
        Err((c, d, retry)) => {
            let mut e = json!({"ok": false, "error_code": c, "description": d});
            if let Some(r) = retry {
                e["parameters"] = json!({"retry_after": r});
            }
            (*c, e)
        }
    };
    let text = text.to_string();
    let reply = format!("HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
    let _ = s.write_all(reply.as_bytes()).await;
    let _ = s.shutdown().await;
}

async fn answer(fake: &Shared, token: &str, method: &str, body: &Value, raw: &[u8]) -> Result<Value, (i64, String, Option<u64>)> {
    let Some((id, username)) = bot_of(token) else { return Err((401, "Unauthorized".into(), None)) };
    fake.lock().unwrap().calls.push(Call { token: token.into(), method: method.into(), body: body.clone(), raw: raw.to_vec(), at: Instant::now(), message_id: None });
    match method {
        "getMe" => Ok(json!({"id": id, "is_bot": true, "first_name": username, "username": username})),
        "getUpdates" => {
            let offset = body["offset"].as_i64().unwrap_or(0);
            // A short long poll: the core's 25 s would slow the tests down for nothing.
            let deadline = Instant::now() + Duration::from_millis(400);
            loop {
                let got: Vec<Value> = fake.lock().unwrap().updates.get(token).map(|v| v.iter().filter(|u| u["update_id"].as_i64().unwrap_or(0) >= offset).cloned().collect()).unwrap_or_default();
                if !got.is_empty() || Instant::now() >= deadline {
                    return Ok(json!(got));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        "sendMessage" | "sendDocument" => {
            let mut f = fake.lock().unwrap();
            if method == "sendMessage" && std::mem::take(&mut f.throttle_once) {
                return Err((429, "Too Many Requests: retry after 1".into(), Some(1)));
            }
            f.next_message += 1;
            let mid = f.next_message;
            if let Some(c) = f.calls.iter_mut().rev().find(|c| c.method == method && c.token == token) {
                c.message_id = Some(mid);
            }
            let chat = body["chat_id"].as_i64().unwrap_or(CHAT);
            Ok(json!({"message_id": f.next_message, "chat": {"id": chat, "type": "supergroup"}, "from": {"id": id, "is_bot": true, "username": username}, "date": 1}))
        }
        _ => Ok(json!(true)),
    }
}

impl Fake {
    fn push(&mut self, token: &str, mut u: Value) -> i64 {
        let id = self.next_update;
        self.next_update += 1;
        u["update_id"] = json!(id);
        self.updates.entry(token.to_string()).or_default().push(u);
        id
    }

    fn sent(&self) -> Vec<Call> {
        self.calls.iter().filter(|c| c.method == "sendMessage" || c.method == "sendDocument").cloned().collect()
    }
}

fn message(from: i64, text: &str, extra: Value) -> Value {
    let mut m = json!({"message_id": 1, "date": 1, "chat": {"id": CHAT, "type": "supergroup", "title": "agents"}, "from": {"id": from, "is_bot": false, "first_name": "Pat"}, "text": text});
    if let Value::Object(o) = extra {
        for (k, v) in o {
            m[k] = v;
        }
    }
    json!({"message": m})
}

fn sent_text(c: &Call) -> String {
    c.body["text"].as_str().map(String::from).unwrap_or_else(|| String::from_utf8_lossy(&c.raw).into_owned())
}

async fn until<T>(secs: u64, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn screen(p: &mut Plain, t: &str) -> String {
    p.call("terminal.read", json!({"terminal": t, "lines": 200})).await["text"].as_str().unwrap_or("").to_string()
}

async fn world(base: &str) -> (Server, Plain) {
    let mut s = Server::new();
    s.extra_env.push(("REGINA_TELEGRAM_API_BASE".into(), base.into()));
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    let h = p.call("hello", hello_params()).await;
    assert!(h["features"].as_array().unwrap().iter().any(|f| f == "telegram_bridge"), "{h}");
    (s, p)
}

async fn shell(p: &mut Plain, name: &str) -> String {
    let r = p.call("terminal.run", json!({"argv": ["sh"], "name": name, "env": {"PS1": "$ ", "ENV": ""}, "size": {"cols": 100, "rows": 30}})).await;
    r["address"].as_str().unwrap().to_string()
}

/// Every file under `dir` but the tokens file, as text.
fn files_but_tokens(dir: &std::path::Path, out: &mut String) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            files_but_tokens(&p, out);
        } else if p.file_name().is_some_and(|n| n != "telegram-tokens.json") {
            out.push_str(&String::from_utf8_lossy(&std::fs::read(&p).unwrap_or_default()));
        }
    }
}

// ------------------------------------------------------------ the tests

/// One tab, one bot: output (notices, screen text, a file, redaction, the 429 wait), input from an
/// allowed person only, a new sender held until allowed, ⛔, tokens never shown, the offset kept
/// over a restart (nothing typed twice).
#[tokio::test(flavor = "multi_thread")]
async fn tg1_one_tab_output_input_and_safety() {
    let (base, fake) = serve_fake().await;
    let (s, mut p) = world(&base).await;
    let t = shell(&mut p, "agent").await;
    let mut answers = String::new();

    // A token Telegram refuses is not kept, and the error does not show it.
    let bad = "999999:FAKE-unknown-token-ZZZZZZZZZZZZZZZZZZ";
    let e = p.call_raw("telegram.general.set", json!({"token": bad})).await;
    assert_eq!(e["error"]["data"]["kind"], "refused", "{e}");
    assert!(!e.to_string().contains("FAKE-unknown"), "{e}");

    let st = p.call("telegram.general.set", json!({"token": TOKEN_A})).await;
    answers.push_str(&st.to_string());
    assert_eq!(st["general"]["token"], true);
    assert_eq!(st["general"]["bot"]["username"], "a_claude_bot");
    let l = p.call("telegram.link.set", json!({"terminal": t, "chat": CHAT, "input": true, "allow": [ME]})).await;
    answers.push_str(&l.to_string());
    assert_eq!(l["token"], "general");
    assert_eq!(l["confirm"], true, "new senders are held by default");
    let mut live = Value::Null;
    for _ in 0..100 {
        live = p.call("telegram.link.get", json!({"terminal": t})).await;
        if live["live_input"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(live["live_input"], true, "{live}");
    answers.push_str(&live.to_string());

    // A notification the program raises goes out as a message; the first one waits out a 429.
    fake.lock().unwrap().throttle_once = true;
    p.call("terminal.send", json!({"terminal": t, "text": r"printf '\033]777;notify;build;tests pass\007'"})).await;
    let note = until(20, "the notice", || fake.lock().unwrap().sent().into_iter().find(|c| c.message_id.is_some() && sent_text(c).contains("tests pass"))).await;
    assert!(sent_text(&note).starts_with("💬"), "{}", sent_text(&note));
    assert_eq!(note.body["chat_id"], CHAT);
    let throttled = fake.lock().unwrap().calls.iter().filter(|c| c.method == "sendMessage").count();
    assert!(throttled >= 2, "sent again after the 429");

    // A turn someone asked for finishes: its words follow; a question: "needs you".
    p.call("terminal.send", json!({"terminal": t, "text": r"printf '\033]7501;state=working\007'; sleep 0.3; printf '\033]7501;state=done:msg=YWxsIGdvb2Q=\007'"})).await;
    let done = until(20, "the finish", || fake.lock().unwrap().sent().into_iter().find(|c| c.message_id.is_some() && sent_text(c).starts_with("✅"))).await;
    assert!(sent_text(&done).contains("finished: all good"), "{}", sent_text(&done));
    p.call("terminal.send", json!({"terminal": t, "text": r"printf '\033]7501;state=blocked:kind=question:msg=YXBwcm92ZSBpdA==\007'"})).await;
    let ask = until(20, "the question", || fake.lock().unwrap().sent().into_iter().find(|c| c.message_id.is_some() && sent_text(c).starts_with("✋"))).await;
    assert!(sent_text(&ask).contains("needs you: approve it"), "{}", sent_text(&ask));
    p.call("terminal.send", json!({"terminal": t, "text": r"printf '\033]7501;state=idle\007'", "force": true})).await;
    until(10, "idle again", || (futures_block(call_once(&s, "terminal.get", json!({"terminal": t})))["status"]["state"] == "idle").then_some(())).await;

    // Screen text: the new lines once the terminal is quiet, secrets redacted.
    p.call("terminal.send", json!({"terminal": t, "text": "echo SCREEN-ONE; echo key=sk-ant-api03-abcdefghijklmnopqrstuvwxyz"})).await;
    let shot = until(20, "screen text", || fake.lock().unwrap().sent().into_iter().find(|c| sent_text(c).contains("SCREEN-ONE") && c.body["parse_mode"] == "HTML")).await;
    let txt = sent_text(&shot);
    assert!(txt.contains("<pre>") && txt.contains("[redacted]"), "{txt}");
    assert!(!txt.contains("abcdefghijklmnopqrstuvwxyz"), "the key never leaves: {txt}");
    let before = fake.lock().unwrap().sent().len();

    // Long output goes as a file.
    p.call("terminal.send", json!({"terminal": t, "text": "for i in $(seq 1 120); do printf '%0150d\\n' $i; done"})).await;
    let doc = until(30, "a file", || fake.lock().unwrap().sent().into_iter().find(|c| c.method == "sendDocument")).await;
    let raw = String::from_utf8_lossy(&doc.raw).into_owned();
    assert!(raw.contains("filename=\"output.txt\"") && raw.contains(&format!("{:0150}", 120)), "the file holds the lines");

    // Pacing: one message a second at most to one chat.
    let times: Vec<Instant> = fake.lock().unwrap().sent().iter().skip(before.saturating_sub(1)).map(|c| c.at).collect();
    for w in times.windows(2) {
        assert!(w[1].duration_since(w[0]) >= Duration::from_millis(900), "paced: {:?}", w[1].duration_since(w[0]));
    }

    // Input: the allowed person's message is typed and run.
    let first = fake.lock().unwrap().push(TOKEN_A, message(ME, "echo TYPED-$((40+2))", json!({})));
    let out = until(15, "the typed command", || {
        let s = futures_block(screen_once(&s, &t));
        s.contains("TYPED-42").then_some(s)
    })
    .await;
    assert!(out.contains("TYPED-42"));

    // Not typed: another chat, an edit, a forward, an unknown sender (held instead), a bot.
    {
        let mut f = fake.lock().unwrap();
        let mut other = message(ME, "echo WRONG-CHAT", json!({}));
        other["message"]["chat"]["id"] = json!(-555);
        f.push(TOKEN_A, other);
        let mut edit = message(ME, "echo WRONG-EDIT", json!({}));
        edit["edited_message"] = edit["message"].take();
        edit.as_object_mut().unwrap().remove("message");
        f.push(TOKEN_A, edit);
        f.push(TOKEN_A, message(ME, "echo WRONG-FORWARD", json!({"forward_origin": {"type": "user", "date": 1, "sender_user": {"id": ME}}})));
        f.push(TOKEN_A, message(STRANGER, "echo WRONG-STRANGER", json!({})));
        let mut bot = message(9999, "echo WRONG-BOT", json!({}));
        bot["message"]["from"]["is_bot"] = json!(true);
        f.push(TOKEN_A, bot);
    }
    let held = until(15, "the held sender", || {
        let l = futures_block(call_once(&s, "telegram.link.get", json!({"terminal": t})));
        (l["pending"].as_array().is_some_and(|a| !a.is_empty())).then_some(l)
    })
    .await;
    assert_eq!(held["pending"][0]["user"], STRANGER, "{held}");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let sc = screen(&mut p, &t).await;
    for w in ["WRONG-CHAT", "WRONG-EDIT", "WRONG-FORWARD", "WRONG-BOT"] {
        assert!(!sc.contains(&format!("echo {w}")), "{w} was typed: {sc}");
    }
    assert!(!sc.contains("echo WRONG-STRANGER"), "held, not typed");
    // Allowing the stranger types what they wrote.
    let l = p.call("telegram.link.approve", json!({"terminal": t, "user": STRANGER, "allow": true})).await;
    assert!(l["allow"].as_array().unwrap().contains(&json!(STRANGER)));
    until(15, "the held message typed", || futures_block(screen_once(&s, &t)).contains("echo WRONG-STRANGER").then_some(())).await;

    // ⛔ in reply to a screen-text message turns screen text off.
    let shot_id = shot_message_id(&fake, "SCREEN-ONE");
    fake.lock().unwrap().push(TOKEN_A, message(ME, "⛔", json!({"reply_to_message": {"message_id": shot_id, "from": {"id": BOT_A, "is_bot": true}}})));
    let l = until(15, "muted", || {
        let l = futures_block(call_once(&s, "telegram.link.get", json!({"terminal": t})));
        l["muted"].as_array().is_some_and(|m| m.contains(&json!("output"))).then_some(l)
    })
    .await;
    answers.push_str(&l.to_string());
    until(10, "the ⛔ answer", || fake.lock().unwrap().sent().into_iter().find(|c| sent_text(c).contains("will not send \"output\""))).await;
    let n = fake.lock().unwrap().sent().len();
    p.call("terminal.send", json!({"terminal": t, "text": "echo AFTER-MUTE"})).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!fake.lock().unwrap().sent().iter().skip(n).any(|c| sent_text(c).contains("AFTER-MUTE")), "muted");
    assert!(!screen(&mut p, &t).await.contains("⛔"), "a ⛔ reply is not typed");
    // Send Again.
    let l = p.call("telegram.link.mute", json!({"terminal": t, "kind": "output", "muted": false})).await;
    assert_eq!(l["muted"], json!([]));
    // A kind turned off from the app: that kind stops, the others go on.
    p.call("telegram.link.mute", json!({"terminal": t, "kind": "message", "muted": true})).await;
    let n = fake.lock().unwrap().sent().len();
    p.call("terminal.send", json!({"terminal": t, "text": r"printf '\033]777;notify;;MUTED-NOTE\007'; echo VISIBLE-$((5*5))"})).await;
    until(15, "screen text still goes", || fake.lock().unwrap().sent().into_iter().skip(n).find(|c| sent_text(c).contains("VISIBLE-25"))).await;
    assert!(!fake.lock().unwrap().sent().iter().skip(n).any(|c| sent_text(c).starts_with("💬")), "a muted kind is not sent");
    let e = p.call_raw("telegram.link.mute", json!({"terminal": t, "kind": "everything"})).await;
    assert_eq!(e["error"]["data"]["kind"], "invalid_params");

    // The offset is kept: after a restart, nothing is typed twice.
    let typed_before = screen(&mut p, &t).await.matches("TYPED-42").count();
    let offset_before = fake.lock().unwrap().calls.iter().rfind(|c| c.method == "getUpdates").unwrap().body["offset"].as_i64().unwrap();
    assert!(offset_before > first, "the offset moved past the first update");
    let calls_before = fake.lock().unwrap().calls.len();
    let r = s.cli(&["server", "restart"]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    s.refresh_pids();
    let mut p = Plain::unix(&s.socket()).await;
    p.call("hello", hello_params()).await;
    let resumed = until(20, "a poll after the restart", || fake.lock().unwrap().calls.iter().skip(calls_before).find(|c| c.method == "getUpdates").cloned()).await;
    assert!(resumed.body["offset"].as_i64().unwrap() >= offset_before, "the new core goes on from the saved offset: {}", resumed.body);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(screen(&mut p, &t).await.matches("TYPED-42").count(), typed_before, "nothing typed twice");

    // Tokens: never in an answer, the CLI's output, the log, or any state file but their own.
    let cli = s.cli(&["telegram", "status"]);
    answers.push_str(&String::from_utf8_lossy(&cli.stdout));
    answers.push_str(&String::from_utf8_lossy(&cli.stderr));
    answers.push_str(&p.call("telegram.status", json!({})).await.to_string());
    answers.push_str(&s.core_log());
    let mut files = String::new();
    files_but_tokens(&s.state_dir(), &mut files);
    for (what, hay) in [("answers", &answers), ("files", &files)] {
        assert!(!hay.contains("FAKE-token"), "a token in the {what}");
    }
    let tokens = std::fs::read_to_string(s.state_dir().join("telegram-tokens.json")).unwrap();
    assert!(tokens.contains(TOKEN_A));
    use std::os::unix::fs::PermissionsExt;
    for f in ["telegram-tokens.json", "telegram.json"] {
        let mode = std::fs::metadata(s.state_dir().join(f)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{f}");
    }
    // Clearing the link takes its terminal's link away.
    let r = p.call("telegram.link.clear", json!({"terminal": t})).await;
    assert_eq!(r["cleared"], true);
    s.stop();
}

/// Two tabs, two bots in one group: a mention or a reply reaches one tab only, an unaddressed
/// message reaches none, and with "hear the other agents" one agent's words reach the other (once).
#[tokio::test(flavor = "multi_thread")]
async fn tg2_two_bots_in_one_group() {
    let (base, fake) = serve_fake().await;
    let (s, mut p) = world(&base).await;
    let a = shell(&mut p, "claude").await;
    let b = shell(&mut p, "codex").await;
    p.call("telegram.link.set", json!({"terminal": a, "token": TOKEN_A, "chat": CHAT, "input": true, "allow": [ME], "screen": false})).await;
    let l = p.call("telegram.link.set", json!({"terminal": b, "token": TOKEN_B, "chat": CHAT, "input": true, "allow": [ME], "screen": false, "hear_agents": true})).await;
    assert_eq!(l["token"], "own");
    assert_eq!(l["bot"]["username"], "b_codex_bot");
    for t in [&a, &b] {
        let mut ok = false;
        for _ in 0..100 {
            if p.call("telegram.link.get", json!({"terminal": t})).await["live_input"] == true {
                ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(ok, "{t} live");
    }
    // Telegram delivers every group message to both administrator bots.
    let both = |text: &str, extra: Value| {
        let mut f = fake.lock().unwrap();
        f.push(TOKEN_A, message(ME, text, extra.clone()));
        f.push(TOKEN_B, message(ME, text, extra));
    };
    both("@b_codex_bot echo ONLY-$((1+1))-B", json!({}));
    until(15, "B typed", || futures_block(screen_once(&s, &b)).contains("ONLY-2-B").then_some(())).await;
    both("echo NOBODY-$((3))", json!({}));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!screen(&mut p, &a).await.contains("ONLY-"), "a mention of B never reaches A");
    for t in [&a, &b] {
        assert!(!screen(&mut p, t).await.contains("NOBODY-3"), "unaddressed with two tabs: nobody");
    }
    // A reply to A's message reaches A only.
    p.call("terminal.send", json!({"terminal": a, "text": r"printf '\033]777;notify;;from-A RELAY-WORDS\007'"})).await;
    let from_a = until(15, "A's message", || fake.lock().unwrap().sent().into_iter().find(|c| c.token == TOKEN_A && sent_text(c).contains("RELAY-WORDS"))).await;
    // ...and B, which hears the other agents, got A's words as input, tagged with A's bot.
    until(15, "the relay", || futures_block(screen_once(&s, &b)).contains("telegram @a_claude_bot").then_some(())).await;
    assert!(!screen(&mut p, &a).await.contains("<regina from"), "never back to the sender");
    let mid = from_a.message_id.expect("A's message has an id");
    both("echo REPLIED-$((7))", json!({"reply_to_message": {"message_id": mid, "from": {"id": BOT_A, "is_bot": true}}}));
    until(15, "A typed the reply", || futures_block(screen_once(&s, &a)).contains("REPLIED-7").then_some(())).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!screen(&mut p, &b).await.contains("REPLIED-7"), "a reply to A is not for B");
    s.stop();
}

/// The switches win over what is already on its way: a held sender allowed while input is off is
/// not typed; and an agent on another machine (an allowed bot the tab hears) is held to the relay's
/// limits like a local one.
#[tokio::test(flavor = "multi_thread")]
async fn tg4_switches_win_and_remote_agents_are_limited() {
    const OTHER_BOT: i64 = 333333;
    let (base, fake) = serve_fake().await;
    let (s, mut p) = world(&base).await;
    let t = shell(&mut p, "agent").await;
    p.call("telegram.general.set", json!({"token": TOKEN_A})).await;
    p.call("telegram.link.set", json!({"terminal": t, "chat": CHAT, "input": true, "allow": [ME, OTHER_BOT], "hear_agents": true, "screen": false})).await;
    until(10, "live input", || (futures_block(call_once(&s, "telegram.link.get", json!({"terminal": t})))["live_input"] == true).then_some(())).await;

    // A stranger is held; input is turned off for the whole machine; allowing them types nothing.
    fake.lock().unwrap().push(TOKEN_A, message(STRANGER, "echo HELD-$((6*7))", json!({})));
    until(15, "the held sender", || futures_block(call_once(&s, "telegram.link.get", json!({"terminal": t})))["pending"].as_array().is_some_and(|a| !a.is_empty()).then_some(())).await;
    p.call("telegram.general.set", json!({"input": false})).await;
    let l = p.call("telegram.link.approve", json!({"terminal": t, "user": STRANGER, "allow": true})).await;
    assert!(l["allow"].as_array().unwrap().contains(&json!(STRANGER)), "{l}");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!screen(&mut p, &t).await.contains("HELD-42"), "typed with input off");
    p.call("telegram.general.set", json!({"input": true})).await;

    // A person writes; then another machine's agent writes twice in a row: once is typed (one relay
    // per pair every 10 s), the second is not.
    let bot = |text: &str| {
        let mut m = message(OTHER_BOT, text, json!({}));
        m["message"]["from"]["is_bot"] = json!(true);
        m
    };
    {
        let mut f = fake.lock().unwrap();
        f.push(TOKEN_A, message(ME, "echo PERSON-$((1+1))", json!({})));
    }
    until(15, "the person's message", || futures_block(screen_once(&s, &t)).contains("PERSON-2").then_some(())).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    fake.lock().unwrap().push(TOKEN_A, bot("echo REMOTE-$((10+1))"));
    until(15, "the remote agent's first message", || futures_block(screen_once(&s, &t)).contains("REMOTE-11").then_some(())).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    fake.lock().unwrap().push(TOKEN_A, bot("echo REMOTE-$((20+2))"));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!screen(&mut p, &t).await.contains("REMOTE-22"), "a second remote message within 10 s was typed");
    s.stop();
}

/// The switch in config.toml no app can undo, and read-only answers.
#[tokio::test(flavor = "multi_thread")]
async fn tg3_turned_off_in_config() {
    let s = Server::new();
    s.write_config("telegram = false\n");
    s.start();
    let mut p = Plain::unix(&s.socket()).await;
    p.call("hello", hello_params()).await;
    for (m, params) in [("telegram.status", json!({})), ("telegram.general.set", json!({"enabled": true})), ("telegram.link.get", json!({"terminal": "t1"}))] {
        let e = p.call_raw(m, params).await;
        assert_eq!(e["error"]["data"]["kind"], "disabled", "{m}: {e}");
    }
    s.stop();
}

// ------------------------------------------------------------ helpers

fn shot_message_id(fake: &Shared, needle: &str) -> i64 {
    fake.lock().unwrap().sent().iter().find(|c| c.message_id.is_some() && sent_text(c).contains(needle)).and_then(|c| c.message_id).unwrap_or_else(|| panic!("no message with {needle}"))
}

async fn screen_once(s: &Server, t: &str) -> String {
    let mut p = Plain::unix(&s.socket()).await;
    p.call("hello", hello_params()).await;
    screen(&mut p, t).await
}

async fn call_once(s: &Server, m: &str, params: Value) -> Value {
    let mut p = Plain::unix(&s.socket()).await;
    p.call("hello", hello_params()).await;
    p.call(m, params).await
}

/// Runs a future to its end from a sync closure (the polling helpers above).
fn futures_block<F: std::future::Future>(f: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}
