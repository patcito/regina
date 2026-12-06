use super::*;
use crate::telegram::store::Link;
use serde_json::json;

const CHAT: i64 = -1001;
const BOT_A: i64 = 111;
const BOT_B: i64 = 222;
const ME: i64 = 42;
const STRANGER: i64 = 666;

struct World {
    saved: Saved,
    bot_of: BTreeMap<String, i64>,
    usernames: HashMap<i64, String>,
    live: BTreeSet<String>,
    input: bool,
}

impl World {
    /// t1 on bot A, t2 on bot B, both in CHAT, both take input from ME.
    fn two() -> World {
        let mut saved = Saved::default();
        for a in ["t1", "t2"] {
            saved.links.insert(a.into(), Link { chat: Some(CHAT), input: true, allow: vec![ME], ..Link::default() });
        }
        World {
            saved,
            bot_of: [("t1".to_string(), BOT_A), ("t2".to_string(), BOT_B)].into(),
            usernames: [(BOT_A, "a_claude_bot".to_string()), (BOT_B, "b_codex_bot".to_string())].into(),
            live: ["t1".to_string(), "t2".to_string()].into(),
            input: true,
        }
    }

    fn one() -> World {
        let mut w = World::two();
        w.saved.links.remove("t2");
        w.bot_of.remove("t2");
        w
    }

    fn decide(&self, bot: i64, u: &Value) -> Vec<Action> {
        let v = View { saved: &self.saved, bot_of: &self.bot_of, usernames: &self.usernames, live: &self.live, input: self.input };
        decide(&v, bot, u, 1000).into_iter().filter(|a| !matches!(a, Action::Seen(_) | Action::HumanSpoke { .. })).collect()
    }
}

fn msg(from: i64, text: &str) -> Value {
    json!({"update_id": 1, "message": {"message_id": 50, "chat": {"id": CHAT, "type": "supergroup", "title": "ops"}, "from": {"id": from, "is_bot": false, "first_name": "Pat"}, "text": text}})
}

fn deliver(addr: &str, text: &str) -> Action {
    Action::Deliver { addr: addr.into(), text: text.into(), user: ME, from_bot: false }
}

fn delivered(a: &[Action]) -> Vec<String> {
    a.iter().filter_map(|x| if let Action::Deliver { addr, .. } = x { Some(addr.clone()) } else { None }).collect()
}

#[test]
fn an_allowed_person_types_into_the_only_tab() {
    let w = World::one();
    assert_eq!(w.decide(BOT_A, &msg(ME, "ls -la")), vec![deliver("t1", "ls -la")]);
}

#[test]
fn a_sender_who_is_not_allowed_never_types() {
    let mut w = World::one();
    w.saved.links.get_mut("t1").unwrap().confirm = false;
    assert_eq!(w.decide(BOT_A, &msg(STRANGER, "rm -rf ~")), vec![Action::Ignore("a sender who is not allowed")]);
    // With confirm on, the message is held, not typed.
    w.saved.links.get_mut("t1").unwrap().confirm = true;
    let a = w.decide(BOT_A, &msg(STRANGER, "rm -rf ~"));
    assert!(matches!(&a[..], [Action::Hold { addr, pending }] if addr == "t1" && pending.user == STRANGER && pending.text == "rm -rf ~"), "{a:?}");
    // A refused sender is not held again.
    w.saved.links.get_mut("t1").unwrap().refused.push(STRANGER);
    assert_eq!(w.decide(BOT_A, &msg(STRANGER, "again")), vec![Action::Ignore("a refused sender")]);
}

#[test]
fn another_chat_is_not_the_linked_one() {
    let w = World::one();
    let mut u = msg(ME, "ls");
    u["message"]["chat"]["id"] = json!(-999);
    assert_eq!(w.decide(BOT_A, &u), vec![Action::Ignore("not a linked chat")]);
    // The same chat seen through a bot the tab does not use.
    assert_eq!(w.decide(BOT_B, &msg(ME, "ls")), vec![Action::Ignore("not a linked chat")]);
}

#[test]
fn edits_forwards_and_anonymous_senders_are_ignored() {
    let w = World::one();
    let mut edit = msg(ME, "ls");
    edit["edited_message"] = edit["message"].take();
    edit.as_object_mut().unwrap().remove("message");
    assert_eq!(w.decide(BOT_A, &edit), vec![Action::Ignore("not a new message")]);
    for (k, val) in [
        ("forward_origin", json!({"type": "user", "date": 1, "sender_user": {"id": ME}})),
        ("forward_from", json!({"id": ME})),
        ("forward_date", json!(1)),
        ("via_bot", json!({"id": 9, "is_bot": true})),
        ("is_automatic_forward", json!(true)),
        ("sender_chat", json!({"id": CHAT})),
    ] {
        let mut u = msg(ME, "ls");
        u["message"][k] = val;
        assert_eq!(w.decide(BOT_A, &u), vec![Action::Ignore("forwarded or not sent by a person")], "{k}");
    }
    let mut u = msg(ME, "ls");
    u["message"].as_object_mut().unwrap().remove("from");
    assert_eq!(w.decide(BOT_A, &u), vec![Action::Ignore("no sender")]);
    let mut u = msg(ME, "x");
    u["message"].as_object_mut().unwrap().remove("text");
    u["message"]["caption"] = json!("ls");
    assert_eq!(w.decide(BOT_A, &u), vec![Action::Ignore("not text")]);
    let long = "x".repeat(TEXT_MAX + 1);
    assert_eq!(w.decide(BOT_A, &msg(ME, &long)), vec![Action::Ignore("empty or too long")]);
}

#[test]
fn switches_turn_input_off() {
    let mut w = World::one();
    w.input = false;
    assert_eq!(w.decide(BOT_A, &msg(ME, "ls")), vec![Action::Ignore("no tab takes input here")]);
    let mut w = World::one();
    w.saved.links.get_mut("t1").unwrap().input = false;
    assert!(delivered(&w.decide(BOT_A, &msg(ME, "ls"))).is_empty());
    let mut w = World::one();
    w.live.clear();
    assert!(delivered(&w.decide(BOT_A, &msg(ME, "ls"))).is_empty(), "a finished terminal");
    // Mentioned explicitly: still not typed when off.
    let mut w = World::one();
    w.saved.links.get_mut("t1").unwrap().input = false;
    assert_eq!(w.decide(BOT_A, &msg(ME, "@a_claude_bot ls")), vec![Action::Ignore("input is off for this tab")]);
    // No allowed sender and no confirm: input is off.
    let mut w = World::one();
    let l = w.saved.links.get_mut("t1").unwrap();
    l.allow.clear();
    l.confirm = false;
    assert!(delivered(&w.decide(BOT_A, &msg(ME, "@a_claude_bot ls"))).is_empty());
}

#[test]
fn a_mention_picks_one_bots_tab() {
    let w = World::two();
    assert_eq!(w.decide(BOT_A, &msg(ME, "@a_claude_bot fix the tests")), vec![deliver("t1", "fix the tests")]);
    assert_eq!(w.decide(BOT_B, &msg(ME, "@a_claude_bot fix the tests")), vec![Action::Ignore("for another bot")]);
    assert_eq!(w.decide(BOT_B, &msg(ME, "@B_Codex_Bot, review it")), vec![deliver("t2", "review it")]);
    // A mention of a person is not addressing.
    let w1 = World::one();
    assert_eq!(w1.decide(BOT_A, &msg(ME, "ask @pat about it")), vec![deliver("t1", "ask @pat about it")]);
    assert_eq!(w.decide(BOT_A, &msg(ME, "@a_claude_bot")), vec![Action::Ignore("only a mention")]);
    // A command meant for another bot is for that bot, never typed here.
    assert_eq!(w1.decide(BOT_A, &msg(ME, "/start@b_codex_bot")), vec![Action::Ignore("for another bot")]);
    assert_eq!(w1.decide(BOT_A, &msg(ME, "/status@A_CLAUDE_BOT now")), vec![deliver("t1", "/status now")]);
}

#[test]
fn a_reply_picks_the_tab_that_sent_the_message() {
    let mut w = World::two();
    w.saved.links.get_mut("t1").unwrap().remember_sent(CHAT, 77, "done");
    let mut u = msg(ME, "yes, go on");
    u["message"]["reply_to_message"] = json!({"message_id": 77, "from": {"id": BOT_A, "is_bot": true}});
    assert_eq!(w.decide(BOT_A, &u), vec![deliver("t1", "yes, go on")]);
    assert_eq!(w.decide(BOT_B, &u), vec![Action::Ignore("a reply to another bot")]);
    // Two tabs on one bot in one chat: the reply is the way, a mention is ambiguous.
    let mut w = World::two();
    w.bot_of.insert("t2".into(), BOT_A);
    w.saved.links.get_mut("t2").unwrap().remember_sent(CHAT, 78, "waiting");
    u["message"]["reply_to_message"]["message_id"] = json!(78);
    assert_eq!(w.decide(BOT_A, &u), vec![deliver("t2", "yes, go on")]);
    assert_eq!(w.decide(BOT_A, &msg(ME, "@a_claude_bot hi")), vec![Action::Ignore("this bot serves several tabs here: reply to the tab's message")]);
}

#[test]
fn unaddressed_messages_follow_the_chats_setting() {
    let mut w = World::two();
    // Two tabs take input here: "one" delivers nothing.
    assert!(delivered(&w.decide(BOT_A, &msg(ME, "hi"))).is_empty());
    assert!(delivered(&w.decide(BOT_B, &msg(ME, "hi"))).is_empty());
    // One of them stops taking input: the other gets it, once (only through its own bot).
    w.saved.links.get_mut("t2").unwrap().input = false;
    assert_eq!(delivered(&w.decide(BOT_A, &msg(ME, "hi"))), ["t1"]);
    assert_eq!(w.decide(BOT_B, &msg(ME, "hi")), vec![Action::Ignore("for another bot's tab")]);
    w.saved.links.get_mut("t2").unwrap().input = true;
    w.saved.unaddressed.insert(CHAT.to_string(), "all".into());
    assert_eq!(delivered(&w.decide(BOT_A, &msg(ME, "hi"))), ["t1"]);
    assert_eq!(delivered(&w.decide(BOT_B, &msg(ME, "hi"))), ["t2"]);
    w.saved.unaddressed.insert(CHAT.to_string(), "none".into());
    let mut w1 = World::one();
    w1.saved.unaddressed.insert(CHAT.to_string(), "none".into());
    assert!(delivered(&w1.decide(BOT_A, &msg(ME, "hi"))).is_empty());
}

#[test]
fn bots_are_heard_only_when_asked_and_allowed() {
    let mut w = World::one();
    let mut u = msg(999, "@a_claude_bot hello from afar");
    u["message"]["from"]["is_bot"] = json!(true);
    assert_eq!(w.decide(BOT_A, &u), vec![Action::Ignore("a bot (not heard by this tab)")]);
    w.saved.links.get_mut("t1").unwrap().hear_agents = true;
    assert_eq!(w.decide(BOT_A, &u), vec![Action::Ignore("a bot (not heard by this tab)")], "still needs its id allowed");
    w.saved.links.get_mut("t1").unwrap().allow.push(999);
    assert_eq!(w.decide(BOT_A, &u), vec![Action::Deliver { addr: "t1".into(), text: "hello from afar".into(), user: 999, from_bot: true }]);
    // A bot of this core: always ignored (the core relays locally).
    let w = World::two();
    let mut u = msg(BOT_B, "@a_claude_bot hi");
    u["message"]["from"]["is_bot"] = json!(true);
    assert_eq!(w.decide(BOT_A, &u), vec![Action::Ignore("a bot of this core (relayed locally)")]);
}

#[test]
fn stop_mutes_the_kind_of_the_message() {
    let mut w = World::one();
    w.saved.links.get_mut("t1").unwrap().remember_sent(CHAT, 90, "output");
    let mut u = msg(ME, "⛔");
    u["message"]["reply_to_message"] = json!({"message_id": 90, "from": {"id": BOT_A, "is_bot": true}});
    assert_eq!(w.decide(BOT_A, &u), vec![Action::Mute { addr: "t1".into(), kind: "output".into(), chat: CHAT, message: 90 }]);
    u["message"]["text"] = json!("⛔\u{fe0f}");
    assert_eq!(w.decide(BOT_A, &u).len(), 1);
    // Not from an allowed person: nothing.
    u["message"]["from"]["id"] = json!(STRANGER);
    assert_eq!(w.decide(BOT_A, &u), vec![Action::Ignore("⛔ from someone not allowed")]);
    // ⛔ that is not a reply is just text, typed.
    assert_eq!(w.decide(BOT_A, &msg(ME, "⛔")), vec![deliver("t1", "⛔")]);
}

#[test]
fn stop_reactions_mute_too() {
    let mut w = World::one();
    w.saved.links.get_mut("t1").unwrap().remember_sent(CHAT, 91, "done");
    let r = |user: i64, old: Value, new: Value| json!({"update_id": 2, "message_reaction": {"chat": {"id": CHAT}, "message_id": 91, "user": {"id": user}, "date": 1, "old_reaction": old, "new_reaction": new}});
    let stop = json!([{"type": "emoji", "emoji": "⛔"}]);
    let thumbs = json!([{"type": "emoji", "emoji": "👎"}]);
    let heart = json!([{"type": "emoji", "emoji": "❤"}]);
    let want = vec![Action::Mute { addr: "t1".into(), kind: "done".into(), chat: CHAT, message: 91 }];
    assert_eq!(w.decide(BOT_A, &r(ME, json!([]), stop.clone())), want);
    assert_eq!(w.decide(BOT_A, &r(ME, json!([]), thumbs.clone())), want);
    assert_eq!(w.decide(BOT_A, &r(ME, json!([]), heart)), vec![Action::Ignore("not a new ⛔")]);
    assert_eq!(w.decide(BOT_A, &r(ME, thumbs.clone(), json!([]))), vec![Action::Ignore("not a new ⛔")], "taking it away");
    assert_eq!(w.decide(BOT_A, &r(STRANGER, json!([]), stop)), vec![Action::Ignore("⛔ from someone not allowed")]);
}

#[test]
fn trailing_backslash_leaves_enter_out() {
    assert_eq!(submit_form("ls"), ("ls".into(), true));
    assert_eq!(submit_form("partial\\"), ("partial".into(), false));
    assert_eq!(submit_form("echo a\\\\"), ("echo a\\".into(), true));
    assert_eq!(submit_form("ls\u{1b}[201~\u{3}\u{9b}x\nnext\tcol"), ("ls[201~x\nnext\tcol".into(), true), "no escapes, no ^C: text only");
    assert_eq!(strip_mention("@A_Claude_Bot: run it", "a_claude_bot"), "run it");
    assert_eq!(strip_mention("hey @a_claude_botx", "a_claude_bot"), "hey @a_claude_botx");
}
