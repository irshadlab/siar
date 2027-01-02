//! End-to-end: two real cores (own identity, database, iroh endpoint) talk
//! through the same `StateHub` + `AppCommand` path the Slint window uses.
//! Only the window is absent (no window behind the `StateHub`).
//!
//! Needs loopback networking; it is `#[ignore]`d by default so a sandbox
//! without sockets doesn't fail the suite:
//!     cargo test -p siar-desktop -- --ignored e2e --nocapture

use std::time::{Duration, Instant};

use siar_domain::{DeliveryState, MessageText};
use std::sync::Arc;

use siar_ui_model::StateHub;
use siar_ui_state::AppCommand;
use tokio::sync::mpsc;

struct Node {
    hub: Arc<StateHub>,
    tx: mpsc::Sender<AppCommand>,
    core: std::sync::Arc<crate::core::Core>,
}

async fn start_node(data_home: &std::path::Path) -> Node {
    // `directories` resolves the data dir from XDG_DATA_HOME at call time,
    // and bootstrap reads it exactly once, so sequential starts get
    // independent identities and databases.
    unsafe { std::env::set_var("XDG_DATA_HOME", data_home) };
    let boot = crate::bootstrap::bootstrap_messaging()
        .await
        .expect("bootstrap");
    let (tx, rx) = mpsc::channel(64);
    let hub = std::sync::Arc::new(StateHub::new(tx.clone()));
    let core = crate::core::start(boot, hub.clone()).await;
    tokio::spawn(crate::core::command_loop(core.clone(), rx));
    wait_until("core ready", || hub.read(|s| s.ready)).await;
    Node { hub, tx, core }
}

async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn two_cores_exchange_a_message_and_the_sender_sees_it_delivered() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-{}", std::process::id()));
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;

    let ticket_a = a.hub.read(|s| s.identity.ticket.clone());
    let ticket_b = b.hub.read(|s| s.identity.ticket.clone());
    assert!(!ticket_a.is_empty() && !ticket_b.is_empty() && ticket_a != ticket_b);

    // Both sides pair (the receiver must know the sender: unknown devices are ignored).
    a.tx.send(AppCommand::PairWithTicket {
        ticket_text: ticket_b,
    })
    .await
    .unwrap();
    b.tx.send(AppCommand::PairWithTicket {
        ticket_text: ticket_a,
    })
    .await
    .unwrap();
    wait_until("A has a selected, sendable conversation", || {
        a.hub
            .read(|s| s.selected.map(|c| s.can_send(c)).unwrap_or(false))
    })
    .await;
    wait_until("B paired", || b.hub.read(|s| s.selected.is_some())).await;
    let conv_a = a.hub.read(|s| s.selected.unwrap());

    // A sends.
    let text = MessageText::parse("hello from A".to_string()).unwrap();
    a.tx.send(AppCommand::SendMessage {
        conversation: conv_a,
        text,
    })
    .await
    .unwrap();

    // B receives it, routed to B's conversation with A, unread because B isn't looking elsewhere.
    wait_until("B received the message", || {
        b.hub.read(|s| {
            s.timelines
                .values()
                .any(|t| t.visible().any(|e| !e.from_me))
        })
    })
    .await;
    let (preview, from_me) = b.hub.read(|s| {
        let c = s
            .conversations
            .ordered()
            .iter()
            .find(|c| c.last_message_preview.is_some())
            .unwrap()
            .clone();
        let e = s
            .timelines
            .values()
            .flat_map(|t| t.visible())
            .next()
            .unwrap()
            .from_me;
        (c.last_message_preview.unwrap(), e)
    });
    assert_eq!(preview, "hello from A");
    assert!(!from_me);

    // The delivery ACK flows back and the poller mirrors it into A's timeline.
    wait_until("A sees Delivered", || {
        a.hub.read(|s| {
            s.timelines
                .get(&conv_a)
                .map(|t| {
                    t.visible()
                        .any(|e| e.from_me && e.delivery_state == DeliveryState::Delivered)
                })
                .unwrap_or(false)
        })
    })
    .await;
}

async fn save_contact(from: &Node, to: &Node, name: &str) {
    let (account, device, ticket) = to.hub.read(|s| {
        (
            s.identity.account.unwrap(),
            s.identity.device.unwrap(),
            s.identity.ticket.clone(),
        )
    });
    from.tx
        .send(AppCommand::SaveContact {
            device_id: device,
            account_id: account,
            display_name: name.into(),
            ticket_text: ticket,
            key_package_b64: None,
        })
        .await
        .unwrap();
    wait_until("contact safety computed", || {
        from.hub.read(|s| s.contact_safety.contains_key(&device))
    })
    .await;
}

fn device_of(n: &Node) -> siar_domain::DeviceId {
    n.hub.read(|s| s.identity.device.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn verification_uses_one_shared_safety_number_and_flags_a_changed_key() {
    use siar_ui_model::VerificationState;
    let tmp = std::env::temp_dir().join(format!("siar-e2e-verify-{}", std::process::id()));
    let (a, b, c) = (
        start_node(&tmp.join("a")).await,
        start_node(&tmp.join("b")).await,
        start_node(&tmp.join("c")).await,
    );
    let (dev_b, dev_a) = (device_of(&b), device_of(&a));

    save_contact(&a, &b, "B").await;
    save_contact(&b, &a, "A").await;

    // Two independent cores, two real key pairs, ONE number.
    let num_a = a.hub.read(|s| s.contact_safety[&dev_b].number.clone());
    let num_b = b.hub.read(|s| s.contact_safety[&dev_a].number.clone());
    assert_eq!(
        num_a, num_b,
        "both sides must read out the same safety number"
    );
    assert_eq!(num_a.split(' ').count(), 12);
    assert_eq!(
        a.hub.read(|s| s.contact_safety[&dev_b].state),
        VerificationState::Unverified
    );

    // The user compares and confirms.
    a.tx.send(AppCommand::SetContactVerified {
        device_id: dev_b,
        verified: true,
    })
    .await
    .unwrap();
    wait_until("verified", || {
        a.hub
            .read(|s| s.contact_safety[&dev_b].state == VerificationState::Verified)
    })
    .await;
    assert_eq!(
        a.hub
            .read(|s| s.banner.visible_issues(&s.security_events).len()),
        0
    );

    // Same contact, DIFFERENT key (device C's ticket under B's ids): never
    // silently trusted, never downgraded to a plain "unverified".
    let (account_b, ticket_c) = (
        b.hub.read(|s| s.identity.account.unwrap()),
        c.hub.read(|s| s.identity.ticket.clone()),
    );
    a.tx.send(AppCommand::SaveContact {
        device_id: dev_b,
        account_id: account_b,
        display_name: "B".into(),
        ticket_text: ticket_c,
        key_package_b64: None,
    })
    .await
    .unwrap();
    wait_until("key change detected", || {
        a.hub
            .read(|s| s.contact_safety[&dev_b].state == VerificationState::KeyChanged)
    })
    .await;
    assert_ne!(
        a.hub.read(|s| s.contact_safety[&dev_b].number.clone()),
        num_a
    );
    // ...and it raised a critical event that the banner shows.
    let shown = a.hub.read(|s| {
        s.banner
            .visible_issues(&s.security_events)
            .iter()
            .map(|e| e.kind)
            .collect::<Vec<_>>()
    });
    assert_eq!(
        shown,
        vec![siar_ui_state::SecurityEventKind::IdentityChanged]
    );
    // Saving the same changed key again must not spam new events.
    let before = a.hub.read(|s| s.security_events.events().len());
    a.tx.send(AppCommand::SetContactVerified {
        device_id: dev_b,
        verified: false,
    })
    .await
    .unwrap();
    wait_until("unmarked", || {
        a.hub
            .read(|s| s.contact_safety[&dev_b].state == VerificationState::Unverified)
    })
    .await;
    assert_eq!(a.hub.read(|s| s.security_events.events().len()), before);
}

fn text_of(e: &siar_ui_state::TimelineWindow) -> String {
    match &e.content {
        siar_domain::MessageContent::Text(t) => t.as_str().to_string(),
        _ => String::new(),
    }
}

async fn say(from: &Node, conversation: siar_domain::ConversationId, body: &str) {
    let text = MessageText::parse(body.to_string()).unwrap();
    from.tx
        .send(AppCommand::SendMessage { conversation, text })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn history_comes_back_from_encrypted_storage_in_pages_and_skips_other_peers() {
    use siar_messaging::PeerTicket;
    let tmp = std::env::temp_dir().join(format!("siar-e2e-history-{}", std::process::id()));
    let (a, b, c) = (
        start_node(&tmp.join("a")).await,
        start_node(&tmp.join("b")).await,
        start_node(&tmp.join("c")).await,
    );
    let ticket = |n: &Node| n.hub.read(|s| s.identity.ticket.clone());
    let (ta, tb, tc) = (ticket(&a), ticket(&b), ticket(&c));

    // everyone who talks to B is paired both ways (unpaired senders are ignored)
    for (node, other) in [(&a, &tb), (&c, &tb), (&b, &ta), (&b, &tc)] {
        node.tx
            .send(AppCommand::PairWithTicket {
                ticket_text: other.clone(),
            })
            .await
            .unwrap();
    }
    let conv_a_side = crate::peers::conversation_for(&PeerTicket::decode(&tb).unwrap()); // A's chat with B
    let conv_c_side = crate::peers::conversation_for(&PeerTicket::decode(&tb).unwrap());
    let b_chat_with_a = crate::peers::conversation_for(&PeerTicket::decode(&ta).unwrap());
    wait_until("pairings", || {
        a.hub.read(|s| s.can_send(conv_a_side)) && b.hub.read(|s| s.can_send(b_chat_with_a))
    })
    .await;

    // 60 from A (more than one page), 1 from C into B's shared inbound
    // stream, then B's own reply.
    for i in 1..=60 {
        say(&a, conv_a_side, &format!("a{i:02}")).await;
    }
    say(&c, conv_c_side, "from-c").await;
    wait_until("B has everything", || {
        b.hub.read(|s| {
            s.timelines
                .values()
                .map(|t| t.visible().filter(|e| !e.from_me).count())
                .sum::<usize>()
                >= 61
        })
    })
    .await;
    say(&b, b_chat_with_a, "b-reply").await;
    wait_until("reply stored", || {
        b.hub.read(|s| {
            s.timelines
                .get(&b_chat_with_a)
                .is_some_and(|t| t.visible().any(|e| e.from_me))
        })
    })
    .await;

    // Forget everything in memory — this is what a restart does to the UI.
    b.hub.update(|s| {
        s.timelines.clear();
        s.history.clear();
    });

    // Opening the chat brings back the newest page: 50 of the 61 rows that
    // belong to this chat (60 from A + B's reply). C's message must not be there.
    b.tx.send(AppCommand::OpenConversation(b_chat_with_a))
        .await
        .unwrap();
    wait_until("first page", || {
        b.hub
            .read(|s| s.history.get(&b_chat_with_a).is_some_and(|h| h.loaded))
    })
    .await;
    let (n, exhausted) = b.hub.read(|s| {
        (
            s.timelines[&b_chat_with_a].visible().count(),
            s.history[&b_chat_with_a].exhausted,
        )
    });
    assert_eq!(n, 50);
    assert!(!exhausted, "11 older messages remain");
    let preview = b.hub.read(|s| {
        s.conversations
            .ordered()
            .iter()
            .find(|c| c.id == b_chat_with_a)
            .unwrap()
            .last_message_preview
            .clone()
    });
    assert_eq!(preview.as_deref(), Some("You: b-reply"));

    // The rest, on request.
    b.tx.send(AppCommand::LoadEarlierMessages {
        conversation: b_chat_with_a,
    })
    .await
    .unwrap();
    wait_until("older page", || {
        b.hub.read(|s| s.history[&b_chat_with_a].exhausted)
    })
    .await;
    let all = b.hub.read(|s| {
        s.timelines[&b_chat_with_a]
            .visible()
            .cloned()
            .collect::<Vec<_>>()
    });
    assert_eq!(all.len(), 61, "60 from A + B's reply");
    let bodies: Vec<String> = all.iter().map(text_of).collect();
    assert!(
        !bodies.iter().any(|t| t == "from-c"),
        "another peer's message leaked into this chat"
    );
    // order and ownership survive storage
    let from_a: Vec<&String> = bodies.iter().filter(|t| t.starts_with('a')).collect();
    let mut sorted = from_a.clone();
    sorted.sort();
    assert_eq!(from_a, sorted, "A's messages stay in send order");
    assert_eq!(bodies.last().map(String::as_str), Some("b-reply"));
    assert!(all.last().unwrap().from_me);
    assert!(all[..60].iter().all(|e| !e.from_me));
    // sent message state came from storage too, not "Saving…" forever
    let reply_state = all.last().unwrap().delivery_state;
    assert_ne!(reply_state, siar_domain::DeliveryState::Local);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn unread_badges_and_read_state_survive_a_restart() {
    use siar_messaging::PeerTicket;
    let tmp = std::env::temp_dir().join(format!("siar-e2e-unread-{}", std::process::id()));
    let (a, b) = (
        start_node(&tmp.join("a")).await,
        start_node(&tmp.join("b")).await,
    );
    let (ta, tb) = (
        a.hub.read(|s| s.identity.ticket.clone()),
        b.hub.read(|s| s.identity.ticket.clone()),
    );
    a.tx.send(AppCommand::PairWithTicket {
        ticket_text: tb.clone(),
    })
    .await
    .unwrap();
    b.tx.send(AppCommand::PairWithTicket {
        ticket_text: ta.clone(),
    })
    .await
    .unwrap();
    let a_chat = crate::peers::conversation_for(&PeerTicket::decode(&tb).unwrap());
    let b_chat = crate::peers::conversation_for(&PeerTicket::decode(&ta).unwrap());
    wait_until("paired", || {
        a.hub.read(|s| s.can_send(a_chat)) && b.hub.read(|s| s.selected == Some(b_chat))
    })
    .await;

    // B is looking at the chat: arriving messages are read, and that sticks.
    for i in 1..=2 {
        say(&a, a_chat, &format!("seen{i}")).await;
    }
    wait_until("B got 2", || {
        b.hub.read(|s| {
            s.timelines
                .get(&b_chat)
                .is_some_and(|t| t.visible().filter(|e| !e.from_me).count() == 2)
        })
    })
    .await;
    assert_eq!(unread(&b, b_chat), 0, "on-screen messages are not unread");

    // B looks away; three more arrive.
    b.hub.update(|s| s.selected = None);
    for i in 1..=3 {
        say(&a, a_chat, &format!("new{i}")).await;
    }
    wait_until("B has 3 unread", || unread(&b, b_chat) == 3).await;

    // "Restart" B's UI: forget memory, then run the start-up restore.
    b.hub.update(|s| {
        s.timelines.clear();
        s.history.clear();
        s.conversations.set_unread(b_chat, 0);
    });
    b.core.preload_history().await;
    assert_eq!(
        unread(&b, b_chat),
        3,
        "the badge comes back from storage + the saved mark"
    );

    // Opening the chat reads it; a second restart shows nothing unread.
    b.tx.send(AppCommand::OpenConversation(b_chat))
        .await
        .unwrap();
    wait_until("read", || unread(&b, b_chat) == 0).await;
    b.hub.update(|s| {
        s.selected = None;
        s.timelines.clear();
        s.history.clear();
    });
    b.core.preload_history().await;
    assert_eq!(unread(&b, b_chat), 0, "read state persisted");
}

fn unread(n: &Node, c: siar_domain::ConversationId) -> u32 {
    n.hub.read(|s| {
        s.conversations
            .ordered()
            .iter()
            .find(|x| x.id == c)
            .map(|x| x.unread_count)
            .unwrap_or(0)
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn groups_and_the_shared_key_package_come_back_after_a_restart() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-groups-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let first = start_node(&tmp.join("a")).await;
    let founder = first.hub.read(|s| s.identity.account.unwrap());
    let key_package_before = first.hub.read(|s| s.identity.key_package.clone());
    assert!(!key_package_before.is_empty());

    first
        .tx
        .send(AppCommand::CreateGroup { founder })
        .await
        .unwrap();
    wait_until("group created", || {
        first.hub.read(|s| s.groups.ordered().len() == 1)
    })
    .await;
    let conversation = first.hub.read(|s| s.groups.ordered()[0].conversation_id);

    // "Restart": a brand-new core over the same data directory.
    let second = start_node(&tmp.join("a")).await;
    wait_until("group restored into the UI", || {
        second.hub.read(|s| s.groups.get(conversation).is_some())
    })
    .await;
    assert!(
        second.hub.read(|s| s.is_group(conversation)),
        "it is in the chat list as a group"
    );
    assert!(second
        .hub
        .read(|s| s.groups.get(conversation).unwrap().is_admin));
    // the key package handed out before the restart is still the one shown
    assert_eq!(
        second.hub.read(|s| s.identity.key_package.clone()),
        key_package_before
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn group_invite_is_one_step_for_the_admin_and_one_tap_for_the_invitee() {
    use base64::Engine;
    let tmp = std::env::temp_dir().join(format!("siar-e2e-invite-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (a, b) = (
        start_node(&tmp.join("a")).await,
        start_node(&tmp.join("b")).await,
    );
    let ids = |n: &Node| {
        n.hub.read(|s| {
            (
                s.identity.account.unwrap(),
                s.identity.device.unwrap(),
                s.identity.ticket.clone(),
                s.identity.key_package.clone(),
            )
        })
    };
    let ((acct_a, _dev_a, _ticket_a, _), (acct_b, dev_b, ticket_b, kp_b)) = (ids(&a), ids(&b));

    // A needs to know how to reach B (a saved contact, in app terms).
    save_contact(&a, &b, "B").await;

    // Admin: create the group, then add B with B's key package.
    a.tx.send(AppCommand::CreateGroup { founder: acct_a })
        .await
        .unwrap();
    wait_until("group created", || {
        a.hub.read(|s| s.groups.ordered().len() == 1)
    })
    .await;
    let conv = a.hub.read(|s| s.groups.ordered()[0].conversation_id);
    let key_package_bytes = base64::engine::general_purpose::STANDARD
        .decode(kp_b)
        .unwrap();
    a.tx.send(AppCommand::AddGroupMember {
        conversation: conv,
        new_member: acct_b,
        input: siar_ui_state::AddMemberInput {
            peer_account: acct_b,
            peer_device: dev_b,
            peer_ticket_text: ticket_b,
            key_package_bytes,
        },
    })
    .await
    .unwrap();

    // Invitee: the invite arrives already carrying the roster — nothing to paste.
    wait_until("B has an invite", || {
        b.hub.read(|s| !s.pending_invites.pending().is_empty())
    })
    .await;
    assert!(b.hub.read(|s| s.pending_invites.pending()[0].carries_state));
    b.tx.send(AppCommand::AcceptGroupInvite { conversation: conv })
        .await
        .unwrap();
    wait_until("B joined", || b.hub.read(|s| s.groups.get(conv).is_some())).await;
    let (members, is_admin) = b.hub.read(|s| {
        let g = s.groups.get(conv).unwrap();
        (g.member_count, g.is_admin)
    });
    assert_eq!(members, 2);
    assert!(!is_admin, "the invitee is a member, not an admin");
    assert!(
        b.hub.read(|s| s.pending_invites.pending().is_empty()),
        "the invite is consumed"
    );

    // B is looking elsewhere, so what arrives counts as unread.
    b.hub.update(|s| s.selected = None);
    // Group messages flow admin → member…
    a.tx.send(AppCommand::SendGroupMessage {
        conversation: conv,
        text: MessageText::parse("hello group".into()).unwrap(),
    })
    .await
    .unwrap();
    wait_until("B received", || {
        b.hub.read(|s| {
            s.timelines.get(&conv).is_some_and(|t| {
                t.visible()
                    .any(|e| !e.from_me && text_of(e) == "hello group")
            })
        })
    })
    .await;

    // …and member → admin, once B can reach A (a saved contact).
    save_contact(&b, &a, "A").await;
    b.tx.send(AppCommand::SendGroupMessage {
        conversation: conv,
        text: MessageText::parse("hi admin".into()).unwrap(),
    })
    .await
    .unwrap();
    wait_until("A received", || {
        a.hub.read(|s| {
            s.timelines
                .get(&conv)
                .is_some_and(|t| t.visible().any(|e| !e.from_me && text_of(e) == "hi admin"))
        })
    })
    .await;

    // One more for B, after B's own reply (replying clears the badge).
    a.tx.send(AppCommand::SendGroupMessage {
        conversation: conv,
        text: MessageText::parse("for later".into()).unwrap(),
    })
    .await
    .unwrap();
    wait_until("B has it unread", || {
        b.hub.read(|s| {
            s.conversations
                .ordered()
                .iter()
                .any(|c| c.id == conv && c.unread_count == 1)
        })
    })
    .await;

    // Admin removes the member: the roster shrinks and nothing further is readable by them.
    a.tx.send(AppCommand::RemoveGroupMember {
        conversation: conv,
        member: acct_b,
    })
    .await
    .unwrap();
    wait_until("B removed", || {
        a.hub
            .read(|s| s.groups.get(conv).is_some_and(|g| g.members == [acct_a]))
    })
    .await;
    a.tx.send(AppCommand::SendGroupMessage {
        conversation: conv,
        text: MessageText::parse("after removal".into()).unwrap(),
    })
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert!(!b.hub.read(|s| s
        .timelines
        .get(&conv)
        .is_some_and(|t| t.visible().any(|e| text_of(e) == "after removal"))));

    // B never opened the group, so its badge must survive a restart.
    let unread_of = |n: &Node| {
        n.hub.read(|s| {
            s.conversations
                .ordered()
                .iter()
                .find(|c| c.id == conv)
                .map_or(0, |c| c.unread_count)
        })
    };
    let before = unread_of(&b);
    assert!(before > 0, "expected an unread group message");
    b.core.shutdown_transport().await;
    drop(b);
    let b = start_node(&tmp.join("b")).await;
    wait_until("badge restored", || unread_of(&b) == before).await;
    // …and so are the messages it counts.
    wait_until("group history restored", || {
        b.hub.read(|s| {
            s.timelines.get(&conv).is_some_and(|t| {
                let texts: Vec<_> = t.visible().map(text_of).collect();
                texts.iter().any(|t| *t == "for later") && texts.iter().any(|t| *t == "hi admin")
            })
        })
    })
    .await;
}

fn open_events(n: &Node) -> usize {
    n.hub.read(|s| {
        s.security_events
            .events()
            .iter()
            .filter(|e| !e.resolved)
            .count()
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn the_security_log_survives_restarts_and_a_resolved_warning_stays_resolved() {
    use siar_ui_model::VerificationState;
    let tmp = std::env::temp_dir().join(format!("siar-e2e-seclog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (a, b, c) = (
        start_node(&tmp.join("a")).await,
        start_node(&tmp.join("b")).await,
        start_node(&tmp.join("c")).await,
    );
    let dev_b = device_of(&b);

    // Verify B, then present a DIFFERENT key under B's ids: a critical warning.
    save_contact(&a, &b, "B").await;
    a.tx.send(AppCommand::SetContactVerified {
        device_id: dev_b,
        verified: true,
    })
    .await
    .unwrap();
    wait_until("verified", || {
        a.hub
            .read(|s| s.contact_safety[&dev_b].state == VerificationState::Verified)
    })
    .await;
    let (account_b, ticket_c) = (
        b.hub.read(|s| s.identity.account.unwrap()),
        c.hub.read(|s| s.identity.ticket.clone()),
    );
    a.tx.send(AppCommand::SaveContact {
        device_id: dev_b,
        account_id: account_b,
        display_name: "B".into(),
        ticket_text: ticket_c,
        key_package_b64: None,
    })
    .await
    .unwrap();
    wait_until("warning raised", || open_events(&a) == 1).await;

    // ---- restart #1: the warning is still there, and not doubled ----
    let a2 = start_node(&tmp.join("a")).await;
    wait_until("log restored", || {
        a2.hub.read(|s| !s.security_events.events().is_empty())
    })
    .await;
    wait_until("contacts restored", || {
        a2.hub.read(|s| s.contact_safety.contains_key(&dev_b))
    })
    .await;
    assert_eq!(
        open_events(&a2),
        1,
        "the open warning came back, exactly once"
    );
    assert_eq!(
        a2.hub.read(|s| s.contact_safety[&dev_b].state),
        VerificationState::KeyChanged,
        "and the contact is still shown as key-changed"
    );
    assert_eq!(
        a2.hub
            .read(|s| s.banner.visible_issues(&s.security_events).len()),
        1
    );

    // A window resolves it the way a *remote* window must: it sends only the
    // command (it has no say over the daemon's state). The core has to update
    // its own state and persist, or the change would never sync back.
    let event_id = a2.hub.read(|s| s.security_events.events()[0].id);
    a2.tx
        .send(AppCommand::ResolveSecurityEvent {
            event_id: event_id.get(),
        })
        .await
        .unwrap();
    wait_until("the core marks it resolved in its own state", || {
        a2.hub.read(|s| s.security_events.events()[0].resolved)
    })
    .await;
    // give the core a moment to persist it
    tokio::time::sleep(Duration::from_millis(300)).await;

    // ---- restart #2: resolved stays resolved, and is NOT re-raised even
    // though the contact's key is still different ----
    let a3 = start_node(&tmp.join("a")).await;
    wait_until("log restored again", || {
        a3.hub.read(|s| !s.security_events.events().is_empty())
    })
    .await;
    wait_until("contacts restored again", || {
        a3.hub.read(|s| s.contact_safety.contains_key(&dev_b))
    })
    .await;
    assert_eq!(
        a3.hub.read(|s| s.security_events.events().len()),
        1,
        "no duplicate event"
    );
    assert_eq!(open_events(&a3), 0, "resolved stays resolved");
    assert_eq!(
        a3.hub
            .read(|s| s.banner.visible_issues(&s.security_events).len()),
        0
    );
    assert_eq!(
        a3.hub.read(|s| s.contact_safety[&dev_b].state),
        VerificationState::KeyChanged
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_restored_backup_is_the_same_working_account() {
    use siar_messaging::PeerTicket;
    use siar_ui_model::VerificationState;
    let tmp = std::env::temp_dir().join(format!("siar-e2e-restore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (a, b) = (
        start_node(&tmp.join("a")).await,
        start_node(&tmp.join("b")).await,
    );
    let (acct_a, dev_a, kp_a) = a.hub.read(|s| {
        (
            s.identity.account.unwrap(),
            s.identity.device.unwrap(),
            s.identity.key_package.clone(),
        )
    });
    let dev_b = device_of(&b);
    let (ta, tb) = (
        a.hub.read(|s| s.identity.ticket.clone()),
        b.hub.read(|s| s.identity.ticket.clone()),
    );

    // Build up a real account: a saved + verified contact, history, a group.
    save_contact(&a, &b, "Bea").await;
    save_contact(&b, &a, "Ann").await;
    a.tx.send(AppCommand::SetContactVerified {
        device_id: dev_b,
        verified: true,
    })
    .await
    .unwrap();
    wait_until("verified", || {
        a.hub
            .read(|s| s.contact_safety[&dev_b].state == VerificationState::Verified)
    })
    .await;
    let a_chat = crate::peers::conversation_for(&PeerTicket::decode(&tb).unwrap());
    let b_chat = crate::peers::conversation_for(&PeerTicket::decode(&ta).unwrap());
    wait_until("both can send", || {
        a.hub.read(|s| s.can_send(a_chat)) && b.hub.read(|s| s.can_send(b_chat))
    })
    .await;
    for i in 1..=3 {
        say(&a, a_chat, &format!("keep-{i}")).await;
    }
    wait_until("B got them", || {
        b.hub.read(|s| {
            s.timelines
                .get(&b_chat)
                .is_some_and(|t| t.visible().filter(|e| !e.from_me).count() == 3)
        })
    })
    .await;
    a.tx.send(AppCommand::CreateGroup { founder: acct_a })
        .await
        .unwrap();
    wait_until("group", || a.hub.read(|s| s.groups.ordered().len() == 1)).await;
    let group = a.hub.read(|s| s.groups.ordered()[0].conversation_id);
    tokio::time::sleep(Duration::from_millis(500)).await; // let writes settle

    // Disaster recovery: back up, then restore on a "new machine".
    let archive = tmp.join("account.siarbak");
    const PASS: &str = "an adequately long passphrase";
    let summary = siar_backup::create_backup_with(
        &tmp.join("a").join("siar"),
        PASS,
        &archive,
        siar_backup::KdfParams {
            mem_kib: 8,
            iterations: 1,
            lanes: 1,
        },
    )
    .expect("backup");
    assert!(summary.files >= 4);
    let restored_home = tmp.join("restored");
    siar_backup::restore_backup(&archive, PASS, &restored_home.join("siar")).expect("restore");

    let r = start_node(&restored_home).await;
    // identity: the SAME person and device, not a fresh account
    assert_eq!(r.hub.read(|s| s.identity.account), Some(acct_a));
    assert_eq!(r.hub.read(|s| s.identity.device), Some(dev_a));
    assert_eq!(
        r.hub.read(|s| s.identity.key_package.clone()),
        kp_a,
        "the key package already shared still works"
    );
    // contact + verification mark
    wait_until("contacts back", || {
        r.hub.read(|s| s.contact_safety.contains_key(&dev_b))
    })
    .await;
    assert_eq!(
        r.hub.read(|s| s.contact_safety[&dev_b].state),
        VerificationState::Verified
    );
    // group came back with its MLS state
    wait_until("group back", || {
        r.hub.read(|s| s.groups.get(group).is_some())
    })
    .await;
    // readable history: the messages decrypt with the restored keys
    wait_until("history decrypts", || {
        r.hub.read(|s| {
            s.timelines
                .get(&a_chat)
                .is_some_and(|t| t.visible().filter(|e| e.from_me).count() == 3)
        })
    })
    .await;
    let bodies: Vec<String> = r
        .hub
        .read(|s| s.timelines[&a_chat].visible().map(text_of).collect());
    assert_eq!(bodies, ["keep-1", "keep-2", "keep-3"]);
    // and it can still talk to the peer (same transport identity? at least same keys): send works
    say(&r, a_chat, "after-restore").await;
    wait_until("B receives from the restored account", || {
        b.hub.read(|s| {
            s.timelines.get(&b_chat).is_some_and(|t| {
                t.visible()
                    .any(|e| !e.from_me && text_of(e) == "after-restore")
            })
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_second_device_links_through_the_same_commands_the_window_sends() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;

    // A's window opens an offer and shows the code.
    a.hub.dispatch(AppCommand::LinkOpenOffer);
    wait_until("the offer is shown", || {
        a.hub.read(|s| s.link.offer.is_some())
    })
    .await;
    let offer = a.hub.read(|s| s.link.offer.clone()).unwrap();

    // A wrong code is refused: nothing waits for approval.
    b.hub.dispatch(AppCommand::LinkJoin {
        ticket_text: offer.ticket.clone(),
        code: "AAAA-AAAA-AAAA-AAAA".into(),
    });
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(a.hub.read(|s| s.link.pending.is_empty()));

    // The right code: the request waits for a person.
    b.hub.dispatch(AppCommand::LinkJoin {
        ticket_text: offer.ticket.clone(),
        code: offer.code.clone(),
    });
    wait_until("the request waits on A", || {
        a.hub.read(|s| !s.link.pending.is_empty())
    })
    .await;
    let waiting = a.hub.read(|s| s.link.pending[0].clone());
    assert_eq!(waiting.fingerprint.len(), 8);
    assert_eq!(
        a.hub.read(|s| s.devices.all().len()),
        1,
        "nothing before approval"
    );
    assert!(
        a.hub.read(|s| s.link.offer.is_none()),
        "the code is single-use: it is gone once a request used it"
    );

    // A person approves; both sides then list each other.
    a.hub.dispatch(AppCommand::LinkApprove {
        device: waiting.device_id,
        share_contacts: false,
    });
    wait_until("B lists A", || b.hub.read(|s| s.devices.all().len() == 2)).await;
    wait_until("A lists B", || a.hub.read(|s| s.devices.all().len() == 2)).await;
    assert!(a.hub.read(|s| s.link.pending.is_empty()));
    assert!(b.hub.read(|s| s.link.restart_needed));
    assert!(!a.hub.read(|s| s.link.restart_needed));
}

fn notice_of(n: &Node) -> Option<(siar_ui_model::NoticeLevel, String)> {
    n.hub
        .read(|s| s.notice.as_ref().map(|x| (x.level, x.text.clone())))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_wrong_link_code_is_rejected_on_the_joining_device_right_away() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-link-deny-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;

    a.hub.dispatch(AppCommand::LinkOpenOffer);
    wait_until("the offer is shown", || {
        a.hub.read(|s| s.link.offer.is_some())
    })
    .await;
    let offer = a.hub.read(|s| s.link.offer.clone()).unwrap();

    b.hub.dispatch(AppCommand::LinkJoin {
        ticket_text: offer.ticket.clone(),
        code: "AAAA-AAAA-AAAA-AAAA".into(),
    });
    // The joining device itself must say so — within seconds, not after the 10-minute wait.
    wait_until("B is told the request was refused", || {
        notice_of(&b).is_some_and(|(_, t)| t.contains("did not accept"))
    })
    .await;
    let (level, text) = notice_of(&b).unwrap();
    assert_eq!(level, siar_ui_model::NoticeLevel::Warning);
    assert!(
        text.contains("try again"),
        "the notice must say what to do next: {text}"
    );
    // ...without revealing *why* (wrong vs expired vs declined is an oracle for guessers).
    assert!(
        b.core.link_join.lock().unwrap().is_none(),
        "nothing keeps waiting"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn an_unanswered_join_request_ends_with_one_message_not_silence() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-link-expire-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;

    // B has asked A and the 10 minutes are up (no reply ever came).
    let approver = siar_messaging::PeerTicket::decode(&a.hub.read(|s| s.identity.ticket.clone()))
        .unwrap()
        .endpoint_addr
        .id;
    *b.core.link_join.lock().unwrap() = Some(crate::link_flow::JoinWait {
        approver,
        approver_ticket: String::new(),
        until: Instant::now(),
    });
    b.hub.update(|s| s.notice = None);

    b.core.refresh_link_state(); // what the 5-second tick does
    let (level, text) = notice_of(&b).expect("a message, not silence");
    assert_eq!(level, siar_ui_model::NoticeLevel::Warning);
    assert!(text.contains("No answer"), "{text}");
    assert!(b.core.link_join.lock().unwrap().is_none());

    // Exactly once: the next ticks must not repeat it.
    b.hub.update(|s| s.notice = None);
    b.core.refresh_link_state();
    assert!(notice_of(&b).is_none(), "the expiry notice must not repeat");
}

/// Link `b` to `a` through the same commands the window sends. `share`: give B A's contacts.
async fn link_devices(a: &Node, b: &Node, share: bool) {
    a.hub.dispatch(AppCommand::LinkOpenOffer);
    wait_until("offer", || a.hub.read(|s| s.link.offer.is_some())).await;
    let offer = a.hub.read(|s| s.link.offer.clone()).unwrap();
    b.hub.dispatch(AppCommand::LinkJoin {
        ticket_text: offer.ticket,
        code: offer.code,
    });
    wait_until("request waits on A", || {
        a.hub.read(|s| !s.link.pending.is_empty())
    })
    .await;
    let waiting = a.hub.read(|s| s.link.pending[0].device_id);
    a.hub.dispatch(AppCommand::LinkApprove {
        device: waiting,
        share_contacts: share,
    });
    wait_until("both list each other", || {
        a.hub.read(|s| s.devices.all().len() == 2) && b.hub.read(|s| s.devices.all().len() == 2)
    })
    .await;
}

fn ticket_of(n: &Node) -> String {
    n.hub.read(|s| s.identity.ticket.clone())
}

fn conv_of_ticket(t: &str) -> siar_domain::ConversationId {
    crate::peers::conversation_for(&siar_messaging::PeerTicket::decode(t).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_contact_added_after_linking_reaches_the_other_device_in_both_directions() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-push-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await; // first device
    let b = start_node(&tmp.join("b")).await; // second device
    let c = start_node(&tmp.join("c")).await; // a contact A makes later
    let d = start_node(&tmp.join("d")).await; // a contact B makes later
    link_devices(&a, &b, true).await;

    // Linking is over; only now does A meet Carol.
    let (tc, td) = (ticket_of(&c), ticket_of(&d));
    a.hub.dispatch(AppCommand::PairWithTicket {
        ticket_text: tc.clone(),
    });
    let conv_c = conv_of_ticket(&tc);
    wait_until("B learns the contact A made after linking", || {
        b.hub.read(|s| s.can_send(conv_c))
    })
    .await;

    // And the other way: B meets Dan; A (the approver) learns him.
    b.hub.dispatch(AppCommand::PairWithTicket {
        ticket_text: td.clone(),
    });
    let conv_d = conv_of_ticket(&td);
    wait_until("A learns the contact B made", || {
        a.hub.read(|s| s.can_send(conv_d))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_contact_is_not_pushed_to_a_device_the_person_chose_not_to_share_contacts_with() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-noshare-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;
    let c = start_node(&tmp.join("c")).await;
    link_devices(&a, &b, false).await;

    let tc = ticket_of(&c);
    a.hub.dispatch(AppCommand::PairWithTicket {
        ticket_text: tc.clone(),
    });
    let conv_c = conv_of_ticket(&tc);
    wait_until("A has the contact", || a.hub.read(|s| s.can_send(conv_c))).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !b.hub.read(|s| s.can_send(conv_c)),
        "B was told a contact it was not meant to get"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_removed_device_is_told_directly_leaves_the_account_and_the_remover_stops_retrying() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-revoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;
    link_devices(&a, &b, false).await;
    let b_data = b.core.data_dir.clone();
    assert!(b_data.join("joined_account.bin").exists());

    a.hub.dispatch(AppCommand::LinkRevoke {
        device: device_of(&b),
    });
    wait_until("B has left the account", || {
        !b_data.join("joined_account.bin").exists()
    })
    .await;
    wait_until("B is told", || {
        notice_of(&b).is_some_and(|(_, t)| t.contains("removed from the account"))
    })
    .await;
    assert_eq!(
        b.hub.read(|s| s.devices.all().len()),
        1,
        "B lists only itself now"
    );
    wait_until("A stops retrying once B confirms", || {
        crate::link_flow::tombstone_count(&a.core.data_dir) == 0
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_removal_that_could_not_be_delivered_at_first_is_delivered_on_retry() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-retry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;
    link_devices(&a, &b, false).await;
    let b_data = b.core.data_dir.clone();

    // The notice is on file (the first attempt never landed), B still thinks it is a member.
    crate::link_flow::add_tombstone(
        &a.core.data_dir,
        device_of(&b),
        ticket_of(&b),
        10_000_000_000_000,
    );
    assert!(b_data.join("joined_account.bin").exists());

    a.core.deliver_tombstones().await; // what the periodic tick / start-up does
    wait_until("B leaves on the retry", || {
        !b_data.join("joined_account.bin").exists()
    })
    .await;
    wait_until("the retry is confirmed and stops", || {
        crate::link_flow::tombstone_count(&a.core.data_dir) == 0
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_forged_removal_from_anyone_but_the_approver_is_ignored_and_stale_notices_expire() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-forged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;
    let c = start_node(&tmp.join("c")).await; // a stranger
    link_devices(&a, &b, false).await;
    let b_data = b.core.data_dir.clone();

    // C tells B "you were removed". B must not obey: only its approver can say that.
    let b_addr = siar_messaging::PeerTicket::decode(&ticket_of(&b))
        .unwrap()
        .endpoint_addr;
    c.core
        .service
        .send_wire(
            b_addr,
            &siar_protocol::WireMessage::Link(siar_protocol::link::LinkMessage::DeviceRemoved {
                device_id: device_of(&b),
            }),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        b_data.join("joined_account.bin").exists(),
        "B left on a stranger's say-so"
    );
    assert_eq!(b.hub.read(|s| s.devices.all().len()), 2);

    // A notice older than the retention period is dropped, not retried forever.
    crate::link_flow::add_tombstone(
        &a.core.data_dir,
        siar_domain::DeviceId::new(),
        ticket_of(&c),
        1,
    );
    assert_eq!(crate::link_flow::tombstone_count(&a.core.data_dir), 1);
    a.core.deliver_tombstones().await;
    assert_eq!(crate::link_flow::tombstone_count(&a.core.data_dir), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_message_to_a_contact_with_two_devices_shows_each_devices_own_delivery() {
    use siar_domain::DeliveryState;
    let tmp = std::env::temp_dir().join(format!("siar-e2e-perdevice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await; // Alice, first device
    let b = start_node(&tmp.join("b")).await; // Alice, second device
    let c = start_node(&tmp.join("c")).await; // Carol sends

    let (ta, tc) = (ticket_of(&a), ticket_of(&c));
    let (conv_a_c, conv_c_a) = (conv_of_ticket(&tc), conv_of_ticket(&ta));
    a.hub.dispatch(AppCommand::PairWithTicket {
        ticket_text: tc.clone(),
    });
    c.hub.dispatch(AppCommand::PairWithTicket {
        ticket_text: ta.clone(),
    });
    wait_until("A and C paired", || {
        a.hub.read(|s| s.can_send(conv_a_c)) && c.hub.read(|s| s.can_send(conv_c_a))
    })
    .await;
    link_devices(&a, &b, true).await;
    wait_until("C recorded Alice's second device", || {
        !c.core
            .contact_devices
            .lock()
            .unwrap()
            .siblings_of(conv_c_a)
            .is_empty()
    })
    .await;

    c.hub.dispatch(AppCommand::SendMessage {
        conversation: conv_c_a,
        text: siar_domain::MessageText::parse("hello both".into()).unwrap(),
    });
    let sent = || {
        c.hub.read(|s| {
            s.timelines.get(&conv_c_a).and_then(|t| {
                t.visible()
                    .filter(|e| e.from_me)
                    .last()
                    .map(|e| e.message_id)
            })
        })
    };
    wait_until("Carol's message exists", || sent().is_some()).await;
    let id = sent().unwrap();

    // Each of Alice's devices reports for itself, attributed to the right device.
    wait_until("both devices confirm", || {
        let d = c.core.delivery_by_device(id);
        d.len() == 2 && d.iter().all(|x| x.state == DeliveryState::Delivered)
    })
    .await;
    let d = c.core.delivery_by_device(id);
    assert_eq!(
        d[0].device, None,
        "first entry is the contact's first device"
    );
    assert_eq!(
        d[1].device,
        Some(device_of(&b)),
        "second entry is Bob’s device"
    );

    // The "any device" rule: put the first device back to "sent, unconfirmed" while the other
    // device has it. The message must read as delivered, not stall at sent.
    c.core
        .messages
        .update_delivery_state(id, DeliveryState::Sent)
        .unwrap();
    c.hub.update(|s| {
        s.timeline_mut(conv_c_a)
            .update_delivery_state(id, DeliveryState::Sent)
    });
    wait_until("the overall state follows the device that has it", || {
        c.hub.read(|s| {
            s.timelines.get(&conv_c_a).and_then(|t| {
                t.visible()
                    .find(|e| e.message_id == id)
                    .map(|e| e.delivery_state)
            }) == Some(DeliveryState::Delivered)
        })
    })
    .await;

    // The window asks for this message's info: it gets one row per device, attributed.
    c.hub
        .dispatch(AppCommand::LoadMessageInfo { message_id: id });
    wait_until("the info panel has its rows", || {
        c.hub
            .read(|s| s.message_info.get(id).is_some_and(|d| d.len() == 2))
    })
    .await;
    let rows = c.hub.read(|s| s.message_info.get(id).unwrap().to_vec());
    assert_eq!(rows[0].device, None);
    assert_eq!(rows[1].device, Some(device_of(&b)));
    // Closing it makes the daemon forget and stop refreshing it.
    c.hub
        .dispatch(AppCommand::CloseMessageInfo { message_id: id });
    wait_until("the info is dropped", || {
        c.hub.read(|s| s.message_info.get(id).is_none())
    })
    .await;
    assert!(c.core.watched_info.lock().unwrap().is_empty());
}

/// `joiner` asks `approver` to link it, and `approver`'s person says yes (no contact sharing).
async fn join_through(approver: &Node, joiner: &Node) {
    approver.hub.dispatch(AppCommand::LinkOpenOffer);
    wait_until("offer shown", || {
        approver.hub.read(|s| s.link.offer.is_some())
    })
    .await;
    let offer = approver.hub.read(|s| s.link.offer.clone()).unwrap();
    joiner.hub.dispatch(AppCommand::LinkJoin {
        ticket_text: offer.ticket,
        code: offer.code,
    });
    wait_until("request waits", || {
        approver.hub.read(|s| !s.link.pending.is_empty())
    })
    .await;
    let waiting = approver.hub.read(|s| s.link.pending[0].device_id);
    approver.hub.dispatch(AppCommand::LinkApprove {
        device: waiting,
        share_contacts: false,
    });
    wait_until("joiner is in", || {
        joiner.core.data_dir.join("joined_account.bin").exists()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_delegated_device_links_a_third_device_without_ever_holding_the_root_key() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-delegate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await; // created the account, holds root.key
    let b = start_node(&tmp.join("b")).await; // joined through A
    let c = start_node(&tmp.join("c")).await; // wants to join through B
    link_devices(&a, &b, false).await;

    // Before any grant, B cannot approve anyone: it says why, and shows no offer.
    b.hub.dispatch(AppCommand::LinkOpenOffer);
    wait_until("B explains", || {
        notice_of(&b).is_some_and(|(_, t)| t.contains("Only the device that created this account"))
    })
    .await;
    assert!(b.hub.read(|s| s.link.offer.is_none()));

    // A allows B. The key itself stays on A.
    a.hub.dispatch(AppCommand::LinkGrantApproval {
        device: device_of(&b),
    });
    wait_until("B holds the grant", || {
        crate::delegation_chain::DelegationFile::load(&b.core.data_dir)
            .mine
            .is_some()
    })
    .await;
    assert!(
        !b.core.data_dir.join("root.key").exists(),
        "the root key must never reach B"
    );

    // Now C joins through B, and trusts the chain (B's signature + A's delegation).
    join_through(&b, &c).await;
    assert!(!c.core.data_dir.join("root.key").exists());
    assert_eq!(
        crate::link_flow::known_root_public_key(&c.core.data_dir),
        crate::link_flow::known_root_public_key(&a.core.data_dir),
        "C is in A's account, under A's root key"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn taking_the_permission_back_stops_the_delegate_from_approving() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-undelegate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;
    link_devices(&a, &b, false).await;
    a.hub.dispatch(AppCommand::LinkGrantApproval {
        device: device_of(&b),
    });
    wait_until("B holds the grant", || {
        crate::delegation_chain::DelegationFile::load(&b.core.data_dir)
            .mine
            .is_some()
    })
    .await;

    a.hub.dispatch(AppCommand::LinkRevokeApproval {
        device: device_of(&b),
    });
    wait_until("B loses it", || {
        crate::delegation_chain::DelegationFile::load(&b.core.data_dir)
            .mine
            .is_none()
    })
    .await;
    b.hub.update(|s| s.notice = None);
    b.hub.dispatch(AppCommand::LinkOpenOffer);
    wait_until("B is refused again", || {
        notice_of(&b).is_some_and(|(_, t)| t.contains("Only the device that created this account"))
    })
    .await;
    assert!(b.hub.read(|s| s.link.offer.is_none()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_forged_or_misdirected_grant_is_ignored() {
    use siar_identity_multidevice::delegation::ApprovalDelegation;
    use siar_identity_multidevice::root_key::RootIdentityKey;
    let tmp = std::env::temp_dir().join(format!("siar-e2e-forged-grant-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;
    let stranger = start_node(&tmp.join("s")).await;
    link_devices(&a, &b, false).await;

    // A stranger tries to make itself B's approver with a delegation signed by its own "root".
    let b_ticket = siar_messaging::PeerTicket::decode(&ticket_of(&b)).unwrap();
    let joined_account = crate::link_flow::joined_account_id(&b.core.data_dir).unwrap();
    let fake_root = RootIdentityKey::generate();
    let forged = ApprovalDelegation::issue(
        &fake_root,
        joined_account,
        device_of(&b),
        b_ticket.ed25519_verifying,
        1,
        1_000,
        1_000 + 60_000_000,
    );
    // Also a *valid shape* delegation naming a different device.
    let wrong_device = ApprovalDelegation::issue(
        &fake_root,
        joined_account,
        siar_domain::DeviceId::new(),
        b_ticket.ed25519_verifying,
        2,
        1_000,
        2_000,
    );
    for d in [forged, wrong_device] {
        stranger
            .core
            .service
            .send_wire(
                b_ticket.endpoint_addr.clone(),
                &siar_protocol::WireMessage::Link(
                    siar_protocol::link::LinkMessage::GrantApproval {
                        delegation: postcard::to_allocvec(&d).unwrap(),
                    },
                ),
            )
            .await
            .unwrap();
    }

    // The decisive case for the signature check: a genuine sibling (A) sends a grant that is
    // correct in every other respect (right account, right device and key, in force now) but is
    // signed by the wrong root. Only the signature can reject it.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let wrong_signature = ApprovalDelegation::issue(
        &fake_root,
        joined_account,
        device_of(&b),
        b_ticket.ed25519_verifying,
        3,
        now - 1_000,
        now + 600_000,
    );
    a.core
        .service
        .send_wire(
            b_ticket.endpoint_addr.clone(),
            &siar_protocol::WireMessage::Link(siar_protocol::link::LinkMessage::GrantApproval {
                delegation: postcard::to_allocvec(&wrong_signature).unwrap(),
            }),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        crate::delegation_chain::DelegationFile::load(&b.core.data_dir)
            .mine
            .is_none(),
        "B accepted a grant it should have refused"
    );
}

/// `admin` creates a group and `member` joins it (the admin-adds, invitee-accepts flow).
async fn make_group_with(admin: &Node, member: &Node, name: &str) -> siar_domain::ConversationId {
    use base64::Engine;
    let (acct_a, acct_m, dev_m, ticket_m, kp_m) = {
        let a = admin.hub.read(|s| s.identity.account.unwrap());
        let (m, d, t, k) = member.hub.read(|s| {
            (
                s.identity.account.unwrap(),
                s.identity.device.unwrap(),
                s.identity.ticket.clone(),
                s.identity.key_package.clone(),
            )
        });
        (a, m, d, t, k)
    };
    save_contact(admin, member, name).await;
    let before = admin.hub.read(|s| s.groups.ordered().len());
    admin
        .tx
        .send(AppCommand::CreateGroup { founder: acct_a })
        .await
        .unwrap();
    wait_until("group created", || {
        admin.hub.read(|s| s.groups.ordered().len() == before + 1)
    })
    .await;
    let conv = admin
        .hub
        .read(|s| s.groups.ordered().last().map(|g| g.conversation_id))
        .unwrap();
    admin
        .tx
        .send(AppCommand::AddGroupMember {
            conversation: conv,
            new_member: acct_m,
            input: siar_ui_state::AddMemberInput {
                peer_account: acct_m,
                peer_device: dev_m,
                peer_ticket_text: ticket_m,
                key_package_bytes: base64::engine::general_purpose::STANDARD
                    .decode(kp_m)
                    .unwrap(),
            },
        })
        .await
        .unwrap();
    wait_until("invite arrives", || {
        member.hub.read(|s| !s.pending_invites.pending().is_empty())
    })
    .await;
    member
        .tx
        .send(AppCommand::AcceptGroupInvite { conversation: conv })
        .await
        .unwrap();
    wait_until("member joined", || {
        member.hub.read(|s| s.groups.get(conv).is_some())
    })
    .await;
    conv
}

fn has_text(n: &Node, conv: siar_domain::ConversationId, text: &str) -> bool {
    n.hub.read(|s| {
        s.timelines
            .get(&conv)
            .is_some_and(|t| t.visible().any(|e| !e.from_me && text_of(e) == text))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_linked_device_joins_the_groups_one_at_a_time_and_leaves_them_when_unlinked() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-groupdev-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await; // admin of two groups
    let x = start_node(&tmp.join("x")).await; // member of group 1
    let y = start_node(&tmp.join("y")).await; // member of group 2
    let b = start_node(&tmp.join("b")).await; // A's second device
    let g1 = make_group_with(&a, &x, "X").await;
    let g2 = make_group_with(&a, &y, "Y").await;

    link_devices(&a, &b, false).await;
    // B restarts into A's account, as the window now does by itself after a join. The old
    // process is gone in real life; here it must be shut down or both would answer as B.
    b.core.service.shutdown().await;
    let b = start_node(&tmp.join("b")).await;
    assert_eq!(
        b.hub.read(|s| s.identity.account),
        a.hub.read(|s| s.identity.account),
        "B is now in A's account"
    );
    assert!(!b.core.link_restart_needed());
    // The old `b` core still holds the old socket in this process; give A the new address.
    crate::link_flow::refresh_sibling_ticket(&a.core.data_dir, device_of(&b), &ticket_of(&b));

    // A asks; B answers with a package; A adds it to the next group; B joins, offers a fresh
    // package; and so on until it is in both. (The periodic tick does this; run it now.)
    a.core.sync_group_devices().await;
    wait_until("A spent a package on B (request/offer worked)", || {
        a.core.groups_added_for(device_of(&b)) >= 1
    })
    .await;
    wait_until("B joined the first group", || {
        b.hub
            .read(|s| s.groups.get(g1).is_some() || s.groups.get(g2).is_some())
    })
    .await;
    wait_until("B is in both groups", || {
        b.hub
            .read(|s| s.groups.get(g1).is_some() && s.groups.get(g2).is_some())
    })
    .await;
    assert_eq!(a.core.groups_added_for(device_of(&b)), 2);
    assert!(
        b.hub.read(|s| s.pending_invites.pending().is_empty()),
        "joined without a prompt"
    );

    // Others' messages now reach B too, in both groups, and so do A's.
    x.tx.send(AppCommand::SendGroupMessage {
        conversation: g1,
        text: MessageText::parse("from x".into()).unwrap(),
    })
    .await
    .unwrap();
    a.tx.send(AppCommand::SendGroupMessage {
        conversation: g2,
        text: MessageText::parse("from a".into()).unwrap(),
    })
    .await
    .unwrap();
    wait_until("B reads group 1 (from X)", || has_text(&b, g1, "from x")).await;
    wait_until("B reads group 2 (from A)", || has_text(&b, g2, "from a")).await;
    wait_until("A still reads group 1", || has_text(&a, g1, "from x")).await;

    // Unlinking B takes it out of both groups; the groups carry on for everyone else.
    a.hub.dispatch(AppCommand::LinkRevoke {
        device: device_of(&b),
    });
    wait_until("B is removed from the groups", || {
        a.core.groups_added_for(device_of(&b)) == 0
    })
    .await;
    x.tx.send(AppCommand::SendGroupMessage {
        conversation: g1,
        text: MessageText::parse("after".into()).unwrap(),
    })
    .await
    .unwrap();
    wait_until("A still reads after the removal", || {
        has_text(&a, g1, "after")
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !has_text(&b, g1, "after"),
        "the removed device must not read new messages"
    );
    assert_eq!(
        a.core.audit.as_ref().expect("audit log").len().await,
        2,
        "one device linked, one removed"
    );
}

/// What the chat list shows for `conversation` on `node`, if it exists.
fn preview_of(node: &Node, conversation: siar_domain::ConversationId) -> Option<String> {
    node.hub.read(|s| {
        s.conversations
            .ordered()
            .iter()
            .find(|c| c.id == conversation)
            .and_then(|c| c.last_message_preview.clone())
    })
}

/// How many attachment messages `conversation` holds on `node`.
fn attachments_in(node: &Node, conversation: siar_domain::ConversationId) -> usize {
    node.hub.read(|s| {
        s.timelines.get(&conversation).map_or(0, |t| {
            t.visible()
                .filter(|m| matches!(m.content, siar_domain::MessageContent::Attachment(_)))
                .count()
        })
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_contacts_second_device_is_the_same_contact_in_both_directions() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-multidev-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await; // Alice, first device
    let b = start_node(&tmp.join("b")).await; // Alice, second device (will join)
    let c = start_node(&tmp.join("c")).await; // Carol

    let ticket = |n: &Node| n.hub.read(|s| s.identity.ticket.clone());
    let (ta, tc) = (ticket(&a), ticket(&c));
    let conv_of =
        |t: &str| crate::peers::conversation_for(&siar_messaging::PeerTicket::decode(t).unwrap());
    let (conv_a_c, conv_c_a) = (conv_of(&tc), conv_of(&ta));

    // Alice and Carol are paired, both ways.
    a.tx.send(AppCommand::PairWithTicket {
        ticket_text: tc.clone(),
    })
    .await
    .unwrap();
    c.tx.send(AppCommand::PairWithTicket {
        ticket_text: ta.clone(),
    })
    .await
    .unwrap();
    wait_until("A and C are paired", || {
        a.hub.read(|s| s.can_send(conv_a_c)) && c.hub.read(|s| s.can_send(conv_c_a))
    })
    .await;

    // Bob joins Alice's account and is given her contacts.
    a.hub.dispatch(AppCommand::LinkOpenOffer);
    wait_until("offer", || a.hub.read(|s| s.link.offer.is_some())).await;
    let offer = a.hub.read(|s| s.link.offer.clone()).unwrap();
    b.hub.dispatch(AppCommand::LinkJoin {
        ticket_text: offer.ticket,
        code: offer.code,
    });
    wait_until("request waits", || {
        a.hub.read(|s| !s.link.pending.is_empty())
    })
    .await;
    let waiting = a.hub.read(|s| s.link.pending[0].clone());
    a.hub.dispatch(AppCommand::LinkApprove {
        device: waiting.device_id,
        share_contacts: true,
    });

    // Bob now has Carol as a contact, under the same conversation id Alice has.
    wait_until("B received Alice's contact", || {
        b.hub.read(|s| s.can_send(conv_a_c))
    })
    .await;
    // Carol was told, verified the announcement, and recorded Bob as a sibling.
    wait_until("C recorded the new device", || {
        !c.core
            .contact_devices
            .lock()
            .unwrap()
            .siblings_of(conv_c_a)
            .is_empty()
    })
    .await;

    // Carol writes once: Alice's two devices both receive it.
    c.hub.dispatch(AppCommand::SendMessage {
        conversation: conv_c_a,
        text: siar_domain::MessageText::parse("hi Alice".into()).unwrap(),
    });
    wait_until("Alice's first device got it", || {
        preview_of(&a, conv_a_c).as_deref() == Some("hi Alice")
    })
    .await;
    wait_until("Alice's second device got it", || {
        preview_of(&b, conv_a_c).as_deref() == Some("hi Alice")
    })
    .await;
    // …and it shows once in Carol's chat, never as a second conversation.
    assert_eq!(c.hub.read(|s| s.conversations.ordered().len()), 1);

    // Alice answers from her SECOND device: it lands in Carol's one chat with her.
    b.hub.dispatch(AppCommand::SendMessage {
        conversation: conv_a_c,
        text: siar_domain::MessageText::parse("hello from my phone".into()).unwrap(),
    });
    wait_until("Carol sees it in her chat with Alice", || {
        preview_of(&c, conv_c_a).as_deref() == Some("hello from my phone")
    })
    .await;
    assert_eq!(
        c.hub.read(|s| s.conversations.ordered().len()),
        1,
        "the second device is not a second contact"
    );

    // Alice writes from her FIRST device: her second device's chat is complete
    // too (it shows what her other device sent), and Carol still sees it once.
    a.hub.dispatch(AppCommand::SendMessage {
        conversation: conv_a_c,
        text: siar_domain::MessageText::parse("from my laptop".into()).unwrap(),
    });
    wait_until("Carol got the laptop message", || {
        preview_of(&c, conv_c_a).as_deref() == Some("from my laptop")
    })
    .await;
    wait_until("Alice's second device mirrors her own message", || {
        // Her own message: the chat list shows it as sent by her.
        preview_of(&b, conv_a_c).as_deref() == Some("You: from my laptop")
    })
    .await;

    // Carol sends a FILE: it reaches both of Alice's devices.
    let file = tmp.join("photo.png");
    std::fs::write(&file, vec![7u8; 2048]).unwrap();
    assert_eq!(
        (attachments_in(&a, conv_a_c), attachments_in(&b, conv_a_c)),
        (0, 0)
    );
    c.hub.dispatch(AppCommand::SendAttachment {
        conversation: conv_c_a,
        path: file.to_string_lossy().into_owned(),
    });
    wait_until("the file reached Alice's first device", || {
        attachments_in(&a, conv_a_c) == 1
    })
    .await;
    wait_until("the file reached Alice's second device", || {
        attachments_in(&b, conv_a_c) == 1
    })
    .await;
    // Files are tracked per device too, not just text: one entry per device, both delivered.
    let file_msg = c
        .hub
        .read(|s| {
            s.timelines.get(&conv_c_a).and_then(|t| {
                t.visible()
                    .filter(|e| e.from_me)
                    .last()
                    .map(|e| e.message_id)
            })
        })
        .expect("Carol's file is in her timeline");
    wait_until("both devices confirm the file", || {
        let d = c.core.delivery_by_device(file_msg);
        d.len() == 2
            && d.iter()
                .all(|x| x.state == siar_domain::DeliveryState::Delivered)
    })
    .await;

    // Alice removes her second device: Carol stops sending to it.
    a.hub.dispatch(AppCommand::LinkRevoke {
        device: waiting.device_id,
    });
    wait_until("Carol forgot the removed device", || {
        c.core
            .contact_devices
            .lock()
            .unwrap()
            .siblings_of(conv_c_a)
            .is_empty()
    })
    .await;
    assert_eq!(
        a.hub.read(|s| s.devices.all().len()),
        1,
        "Alice lists only herself"
    );
    let frozen = preview_of(&b, conv_a_c);
    c.hub.dispatch(AppCommand::SendMessage {
        conversation: conv_c_a,
        text: siar_domain::MessageText::parse("after the removal".into()).unwrap(),
    });
    wait_until("Alice's first device still gets messages", || {
        preview_of(&a, conv_a_c).as_deref() == Some("after the removal")
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        preview_of(&b, conv_a_c),
        frozen,
        "the removed device must receive nothing new"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_new_node_lists_itself_as_this_device() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-thisdev-{}", std::process::id()));
    let a = start_node(&tmp.join("a")).await;
    let (device, listed) = a.hub.read(|s| {
        (
            s.identity.device,
            s.devices.this_device().map(|d| (d.id, d.current_device)),
        )
    });
    assert_eq!(listed, device.map(|d| (d, true)));
    assert_eq!(a.hub.read(|s| s.devices.all().len()), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_restarted_device_keeps_its_address_and_its_peer_keeps_accepting_it() {
    use siar_messaging::PeerTicket;
    let tmp = std::env::temp_dir().join(format!("siar-e2e-address-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (a, b) = (
        start_node(&tmp.join("a")).await,
        start_node(&tmp.join("b")).await,
    );
    let endpoint_of = |n: &Node| {
        PeerTicket::decode(&n.hub.read(|s| s.identity.ticket.clone()))
            .unwrap()
            .endpoint_addr
            .id
    };
    let before = endpoint_of(&a);

    // A is a saved contact of B and vice versa; B already trusts A's address.
    save_contact(&a, &b, "B").await;
    save_contact(&b, &a, "A").await;
    let b_chat_with_a = crate::peers::conversation_for(
        &PeerTicket::decode(&a.hub.read(|s| s.identity.ticket.clone())).unwrap(),
    );

    // A "restarts" (a new core over the same data folder).
    let a2 = start_node(&tmp.join("a")).await;
    assert_eq!(
        endpoint_of(&a2),
        before,
        "the device's address changed across a restart: every saved ticket for it is now stale"
    );

    // …so B, which was never told anything new, still accepts A's messages
    // (routed by sender address) with no re-pairing.
    let a2_chat = a2
        .hub
        .read(|s| s.conversations.ordered().first().map(|c| c.id))
        .expect("B restored as a chat");
    say(&a2, a2_chat, "i am back").await;
    wait_until("B accepts the restarted A", || {
        b.hub.read(|s| {
            s.timelines
                .get(&b_chat_with_a)
                .is_some_and(|t| t.visible().any(|e| !e.from_me && text_of(e) == "i am back"))
        })
    })
    .await;
}

async fn invite(admin: &Node, to: &Node, conv: siar_domain::ConversationId) {
    use base64::Engine;
    let (account, device, ticket, kp) = to.hub.read(|s| {
        (
            s.identity.account.unwrap(),
            s.identity.device.unwrap(),
            s.identity.ticket.clone(),
            s.identity.key_package.clone(),
        )
    });
    admin
        .tx
        .send(AppCommand::AddGroupMember {
            conversation: conv,
            new_member: account,
            input: siar_ui_state::AddMemberInput {
                peer_account: account,
                peer_device: device,
                peer_ticket_text: ticket,
                key_package_bytes: base64::engine::general_purpose::STANDARD
                    .decode(kp)
                    .unwrap(),
            },
        })
        .await
        .unwrap();
}

fn heard(n: &Node, conv: siar_domain::ConversationId, body: &str) -> bool {
    n.hub.read(|s| {
        s.timelines
            .get(&conv)
            .is_some_and(|t| t.visible().any(|e| !e.from_me && text_of(e) == body))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn group_members_reach_each_other_without_contacts_and_after_a_restart() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-discovery-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (a, b, c) = (
        start_node(&tmp.join("a")).await,
        start_node(&tmp.join("b")).await,
        start_node(&tmp.join("c")).await,
    );
    let founder = a.hub.read(|s| s.identity.account.unwrap());

    // The admin builds a group. NO contacts are saved anywhere.
    a.tx.send(AppCommand::CreateGroup { founder })
        .await
        .unwrap();
    wait_until("group", || a.hub.read(|s| s.groups.ordered().len() == 1)).await;
    let conv = a.hub.read(|s| s.groups.ordered()[0].conversation_id);

    invite(&a, &b, conv).await;
    wait_until("B invited", || {
        b.hub.read(|s| !s.pending_invites.pending().is_empty())
    })
    .await;
    b.tx.send(AppCommand::AcceptGroupInvite { conversation: conv })
        .await
        .unwrap();
    wait_until("B joined", || b.hub.read(|s| s.groups.get(conv).is_some())).await;

    invite(&a, &c, conv).await;
    // B, an existing member, sees the roster grow without being told by hand.
    wait_until("B's group shows 3 members", || {
        b.hub
            .read(|s| s.groups.get(conv).is_some_and(|g| g.member_count == 3))
    })
    .await;
    wait_until("C invited", || {
        c.hub.read(|s| !s.pending_invites.pending().is_empty())
    })
    .await;
    c.tx.send(AppCommand::AcceptGroupInvite { conversation: conv })
        .await
        .unwrap();
    wait_until("C joined", || c.hub.read(|s| s.groups.get(conv).is_some())).await;
    assert!(
        a.hub.read(|s| s.contacts.ordered().is_empty()),
        "no contact was ever saved"
    );
    assert!(b.hub.read(|s| s.contacts.ordered().is_empty()));

    // B ↔ C never met, yet each reaches the other (and A).
    let say_group = |n: &Node, body: &str| {
        let text = MessageText::parse(body.to_string()).unwrap();
        let tx = n.tx.clone();
        async move {
            tx.send(AppCommand::SendGroupMessage {
                conversation: conv,
                text,
            })
            .await
            .unwrap()
        }
    };
    say_group(&b, "b says hi").await;
    wait_until("A and C hear B", || {
        heard(&a, conv, "b says hi") && heard(&c, conv, "b says hi")
    })
    .await;
    say_group(&c, "c says hi").await;
    wait_until("A and B hear C", || {
        heard(&a, conv, "c says hi") && heard(&b, conv, "c says hi")
    })
    .await;

    // B restarts. What it learned about A and C was saved, and its MLS state
    // reopened, so it can still reach both — with no contacts to rebuild from.
    let b2 = start_node(&tmp.join("b")).await;
    wait_until("B2 group back", || {
        b2.hub.read(|s| s.groups.get(conv).is_some())
    })
    .await;
    say_group(&b2, "b after restart").await;
    wait_until("A and C hear restarted B", || {
        heard(&a, conv, "b after restart") && heard(&c, conv, "b after restart")
    })
    .await;
}

/// A voice message travels the same encrypted-attachment path as a file: Alice's client writes an
/// `SVM1` file, the core validates and sends it, and Bob fetches, decrypts and validates it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_voice_message_is_encrypted_delivered_and_validated_on_both_ends() {
    use siar_voice_message::{VoiceMessage, DEFAULT_WAVEFORM, FRAME_SAMPLES, SAMPLE_RATE};

    let tmp = std::env::temp_dir().join(format!("siar-e2e-voice-{}", std::process::id()));
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;
    let (ticket_a, ticket_b) = (
        a.hub.read(|s| s.identity.ticket.clone()),
        b.hub.read(|s| s.identity.ticket.clone()),
    );
    a.tx.send(AppCommand::PairWithTicket {
        ticket_text: ticket_b,
    })
    .await
    .unwrap();
    b.tx.send(AppCommand::PairWithTicket {
        ticket_text: ticket_a,
    })
    .await
    .unwrap();
    wait_until("A can send", || {
        a.hub
            .read(|s| s.selected.map(|c| s.can_send(c)).unwrap_or(false))
    })
    .await;
    wait_until("B paired", || b.hub.read(|s| s.selected.is_some())).await;
    let conv_a = a.hub.read(|s| s.selected.unwrap());
    let conv_b = b.hub.read(|s| s.selected.unwrap());

    // A recording as the audio crate produces it (packet bytes are opaque to the container).
    let original = VoiceMessage {
        sample_rate: SAMPLE_RATE,
        pre_skip: 312,
        samples: (100 * FRAME_SAMPLES) as u64 - 312,
        waveform: (0..DEFAULT_WAVEFORM as u8)
            .map(|i| i.wrapping_mul(3))
            .collect(),
        packets: (0..100u8)
            .map(|i| vec![i.wrapping_add(1); 60 + usize::from(i % 9)])
            .collect(),
    };
    std::fs::create_dir_all(&tmp).unwrap();
    let good = tmp.join("note.svm");
    std::fs::write(&good, original.to_bytes()).unwrap();

    // A broken recording is refused on the sender's side and never reaches Bob.
    let bad = tmp.join("broken.svm");
    std::fs::write(&bad, b"SVM1 definitely not a container").unwrap();
    a.hub.dispatch(AppCommand::SendAttachment {
        conversation: conv_a,
        path: bad.to_string_lossy().into_owned(),
    });

    a.hub.dispatch(AppCommand::SendAttachment {
        conversation: conv_a,
        path: good.to_string_lossy().into_owned(),
    });
    wait_until("the voice message reached Bob", || {
        attachments_in(&b, conv_b) >= 1
    })
    .await;
    assert_eq!(
        attachments_in(&b, conv_b),
        1,
        "only the valid recording was delivered"
    );

    let reference = b.hub.read(|s| {
        s.timelines[&conv_b]
            .visible()
            .find_map(|m| match &m.content {
                siar_domain::MessageContent::Attachment(r) => Some(r.clone()),
                _ => None,
            })
            .unwrap()
    });
    assert_eq!(reference.media_type, siar_domain::MediaType::AudioOpus);

    let peer = b.core.peers().ticket(conv_b).cloned().expect("B knows A");
    let received = b
        .core
        .fetch_voice_message(&peer, &reference)
        .await
        .expect("fetch + validate");
    assert_eq!(
        received, original,
        "decrypted container is byte-for-byte what A recorded"
    );
    assert_eq!(received.duration_ms(), original.duration_ms());

    // A reference pretending to be a voice message but typed as an image is refused up front.
    let mut mislabeled = reference.clone();
    mislabeled.media_type = siar_domain::MediaType::ImagePng;
    assert!(b
        .core
        .fetch_voice_message(&peer, &mislabeled)
        .await
        .is_err());
}

#[cfg(feature = "calls")]
mod calls {
    use super::*;
    use siar_call_core::AudioRoute;
    use siar_call_runtime::MediaDevices;
    use siar_domain::MessageContent;
    use siar_domain::MessageId;
    use siar_media_core::{DecodedVideoFrame, RawVideoFrame};
    use siar_ui_state::CallPhase;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A microphone that emits a tone every 20 ms and a speaker that counts.
    struct Tone {
        next: Option<Instant>,
        heard: Arc<AtomicUsize>,
        camera: Option<(u32, u32)>,
        frames: Option<Box<dyn MediaDevices>>,
    }

    impl MediaDevices for Tone {
        fn start_audio(&mut self) {
            self.next.get_or_insert_with(Instant::now);
        }
        fn pull_audio(&mut self) -> Option<Vec<i16>> {
            let next = self.next.filter(|n| Instant::now() >= *n)?;
            self.next = Some(next + Duration::from_millis(20));
            Some(
                (0..960)
                    .map(|i| if i % 100 < 50 { 8000 } else { -8000 })
                    .collect(),
            )
        }
        fn push_audio(&mut self, pcm: &[i16]) {
            let loud = pcm.iter().filter(|s| s.unsigned_abs() > 1000).count();
            self.heard.fetch_add(loud, Ordering::Relaxed);
        }
        fn set_muted(&mut self, _: bool) {}
        fn set_route(&mut self, _: AudioRoute) {}
        fn start_camera(&mut self, width: u32, height: u32, _: u16) {
            self.camera = Some((width, height));
        }
        fn stop_camera(&mut self) {
            self.camera = None;
        }
        fn pull_video(&mut self) -> Option<RawVideoFrame> {
            let (width, height) = self.camera?;
            let (w, h) = (width as usize, height as usize);
            Some(RawVideoFrame {
                resolution: siar_media_core::capability::Resolution::new(width, height),
                y_plane: vec![180; w * h],
                u_plane: vec![128; w / 2 * (h / 2)],
                v_plane: vec![128; w / 2 * (h / 2)],
                timestamp_micros: 0,
            })
        }
        // The real publisher, so the window-facing path is what is tested.
        fn render(&mut self, frame: DecodedVideoFrame) {
            if let Some(real) = self.frames.as_mut() {
                real.render(frame);
            }
        }
        fn close(&mut self) {
            self.next = None;
        }
    }

    async fn start_call_node(
        data_home: &std::path::Path,
        played: Arc<AtomicUsize>,
    ) -> (Node, Arc<AtomicUsize>) {
        unsafe { std::env::set_var("XDG_DATA_HOME", data_home) };
        let mut boot = crate::bootstrap::bootstrap_messaging()
            .await
            .expect("bootstrap");
        let heard = Arc::new(AtomicUsize::new(0));
        boot.calls.voice = Arc::new(FakeVoice { played });
        boot.calls.devices = Box::new(Tone {
            next: None,
            heard: heard.clone(),
            camera: None,
            frames: Some(crate::calls::desktop_devices(&boot.calls.frames)),
        });
        let (tx, rx) = mpsc::channel(64);
        let hub = Arc::new(StateHub::new(tx.clone()));
        let core = crate::core::start(boot, hub.clone()).await;
        tokio::spawn(crate::core::command_loop(core.clone(), rx));
        wait_until("core ready", || hub.read(|s| s.ready && s.calls.available)).await;
        (Node { hub, tx, core }, heard)
    }

    fn phase(n: &Node) -> Option<CallPhase> {
        n.hub.read(|s| s.calls.live.first().map(|c| c.phase))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs loopback networking"]
    async fn a_video_call_publishes_remote_frames_for_the_window() {
        let tmp = std::env::temp_dir().join(format!("siar-e2e-video-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let (a, _) = start_call_node(&tmp.join("a"), Default::default()).await;
        let (b, _) = start_call_node(&tmp.join("b"), Default::default()).await;
        save_contact(&a, &b, "B").await;
        save_contact(&b, &a, "A").await;
        let account_b = b.hub.read(|s| s.identity.account.unwrap());
        tokio::time::sleep(Duration::from_millis(600)).await;
        a.tx.send(AppCommand::StartVideoCall { peer: account_b })
            .await
            .unwrap();
        wait_until("B rings", || phase(&b) == Some(CallPhase::Ringing)).await;
        let call = b.hub.read(|s| {
            assert!(s.calls.live[0].video_call);
            s.calls.live[0].call
        });
        b.tx.send(AppCommand::AcceptCall { call }).await.unwrap();
        let path =
            std::path::PathBuf::from(b.hub.read(|s| s.calls.remote_frames_path.clone().unwrap()));
        wait_until("B has a picture", || {
            siar_ui_model::video_frames::read(&path).is_some_and(|f| f.i420[0] > 150)
        })
        .await;
        let own =
            std::path::PathBuf::from(b.hub.read(|s| s.calls.local_frames_path.clone().unwrap()));
        wait_until("B sees itself", || {
            siar_ui_model::video_frames::read(&own).is_some()
        })
        .await;
        a.tx.send(AppCommand::EndCall { call }).await.unwrap();
        wait_until("preview cleared", || !own.exists()).await;
        wait_until("picture cleared", || !path.exists()).await;
        a.core.shutdown_transport().await;
        b.core.shutdown_transport().await;
    }

    /// Records half a second of tone through the real encoder; counts playback.
    struct FakeVoice {
        played: Arc<AtomicUsize>,
    }

    impl crate::voice::VoiceIo for FakeVoice {
        fn play(&self, pcm: Vec<i16>, _: &std::sync::atomic::AtomicBool) -> Result<(), String> {
            self.played.fetch_add(pcm.len(), Ordering::Relaxed);
            Ok(())
        }
        fn record(
            &self,
            stop: &std::sync::atomic::AtomicBool,
            elapsed: &dyn Fn(u64),
        ) -> Result<Vec<u8>, String> {
            use siar_media_audio::voice_message::{message_front_end, VoiceMessageRecorder};
            let mut r = VoiceMessageRecorder::new(48_000, 1, message_front_end(), 32_000)
                .map_err(|e| e.to_string())?;
            let tone: Vec<i16> = (0..24_000)
                .map(|i| if i % 100 < 50 { 8000 } else { -8000 })
                .collect();
            r.push(&tone).map_err(|e| e.to_string())?;
            elapsed(r.duration_ms());
            while !stop.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(r.finish(32).map_err(|e| e.to_string())?.to_bytes())
        }
    }

    fn voice_reference(n: &Node) -> Option<(MessageId, siar_domain::AttachmentReference)> {
        n.hub.read(|s| {
            let conv = s.selected?;
            s.timelines
                .get(&conv)?
                .visible()
                .find_map(|e| match &e.content {
                    MessageContent::Attachment(r) if !e.from_me => Some((e.message_id, r.clone())),
                    _ => None,
                })
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs loopback networking"]
    async fn a_voice_message_is_recorded_sent_fetched_and_played() {
        let tmp = std::env::temp_dir().join(format!("siar-e2e-voice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let played = Arc::new(AtomicUsize::new(0));
        let (a, _) = start_call_node(&tmp.join("a"), Arc::new(AtomicUsize::new(0))).await;
        let (b, _) = start_call_node(&tmp.join("b"), played.clone()).await;
        let ticket_a = a.hub.read(|s| s.identity.ticket.clone());
        let ticket_b = b.hub.read(|s| s.identity.ticket.clone());
        a.tx.send(AppCommand::PairWithTicket {
            ticket_text: ticket_b,
        })
        .await
        .unwrap();
        b.tx.send(AppCommand::PairWithTicket {
            ticket_text: ticket_a,
        })
        .await
        .unwrap();
        wait_until("paired", || {
            a.hub.read(|s| s.selected.is_some_and(|c| s.can_send(c)))
                && b.hub.read(|s| s.selected.is_some())
        })
        .await;
        let conv = a.hub.read(|s| s.selected.unwrap());

        a.tx.send(AppCommand::StartVoiceRecording { conversation: conv })
            .await
            .unwrap();
        wait_until("recording", || {
            a.hub.read(|s| {
                s.voice
                    .recording
                    .as_ref()
                    .is_some_and(|r| r.elapsed_millis > 0)
            })
        })
        .await;
        a.tx.send(AppCommand::FinishVoiceRecording { send: true })
            .await
            .unwrap();
        wait_until("B has it", || voice_reference(&b).is_some()).await;
        let (message_id, reference) = voice_reference(&b).unwrap();
        b.tx.send(AppCommand::PlayVoiceMessage {
            message_id,
            reference,
        })
        .await
        .unwrap();
        wait_until("played", || {
            played.load(Ordering::Relaxed) >= 24_000 && b.hub.read(|s| s.voice.playback.is_none())
        })
        .await;
        assert!(a.hub.read(|s| s.voice.recording.is_none()));
        a.core.shutdown_transport().await;
        b.core.shutdown_transport().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs loopback networking"]
    async fn a_voice_call_rings_connects_carries_audio_and_lands_in_history() {
        let tmp = std::env::temp_dir().join(format!("siar-e2e-call-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let (a, heard_a) = start_call_node(&tmp.join("a"), Default::default()).await;
        let (b, heard_b) = start_call_node(&tmp.join("b"), Default::default()).await;
        save_contact(&a, &b, "B").await;
        save_contact(&b, &a, "A").await;
        let account_b = b.hub.read(|s| s.identity.account.unwrap());
        // Let both call directories pick the new contacts up.
        tokio::time::sleep(Duration::from_millis(600)).await;

        a.tx.send(AppCommand::StartCall { peer: account_b })
            .await
            .unwrap();
        wait_until("B rings", || phase(&b) == Some(CallPhase::Ringing)).await;
        let (call, name) = b.hub.read(|s| {
            let c = &s.calls.live[0];
            (c.call, c.peer_name.clone())
        });
        assert_eq!(name, "A");
        b.tx.send(AppCommand::AcceptCall { call }).await.unwrap();
        wait_until("both active", || {
            phase(&a) == Some(CallPhase::Active) && phase(&b) == Some(CallPhase::Active)
        })
        .await;
        wait_until("audio both ways", || {
            heard_a.load(Ordering::Relaxed) > 48_000 && heard_b.load(Ordering::Relaxed) > 48_000
        })
        .await;

        a.tx.send(AppCommand::SetCallMuted { call, muted: true })
            .await
            .unwrap();
        wait_until("mute shows", || {
            a.hub
                .read(|s| s.calls.live.first().is_some_and(|c| c.muted))
        })
        .await;

        a.tx.send(AppCommand::EndCall { call }).await.unwrap();
        wait_until("both idle", || phase(&a).is_none() && phase(&b).is_none()).await;
        for n in [&a, &b] {
            wait_until("history", || n.hub.read(|s| s.calls.recent.len() == 1)).await;
            assert!(n.hub.read(|s| !s.calls.recent[0].missed));
        }
        a.core.shutdown_transport().await;
        b.core.shutdown_transport().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn an_emergency_alert_reaches_a_saved_contact() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-sos-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;
    save_contact(&a, &b, "B").await;
    save_contact(&b, &a, "A").await;
    a.tx.send(AppCommand::SendEmergencyAlert {
        kind: siar_ui_state::EmergencyKind::Sos,
        note: "on the roof".into(),
        location: Some((1_000_000, 2_000_000)),
    })
    .await
    .unwrap();
    wait_until("B received the alert", || {
        b.hub.read(|s| {
            s.timelines.values().any(|t| {
                t.visible().any(|e| {
                    !e.from_me && text_of(e).contains("SOS") && text_of(e).contains("roof")
                })
            })
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn search_finds_a_message_in_chat_history() {
    let tmp = std::env::temp_dir().join(format!("siar-e2e-search-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;
    save_contact(&a, &b, "B").await;
    save_contact(&b, &a, "A").await;
    a.tx.send(AppCommand::SendEmergencyAlert {
        kind: siar_ui_state::EmergencyKind::Water,
        note: "blue Bridge".into(),
        location: None,
    })
    .await
    .unwrap();
    wait_until("arrived", || {
        b.hub
            .read(|s| s.timelines.values().any(|t| t.visible().count() > 0))
    })
    .await;
    a.tx.send(AppCommand::SearchMessages {
        query: "bridge".into(),
    })
    .await
    .unwrap();
    wait_until("found", || {
        a.hub
            .read(|s| !s.search.searching && s.search.hits.iter().any(|h| h.from_me))
    })
    .await;
    assert_eq!(a.hub.read(|s| s.search.hits.len()), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs loopback networking"]
async fn a_reply_and_a_reaction_reach_the_other_side() {
    use siar_domain::MessageContent;
    let tmp = std::env::temp_dir().join(format!("siar-e2e-react-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let a = start_node(&tmp.join("a")).await;
    let b = start_node(&tmp.join("b")).await;
    for (me, other) in [(&a, &b), (&b, &a)] {
        let ticket_text = other.hub.read(|s| s.identity.ticket.clone());
        me.tx
            .send(AppCommand::PairWithTicket { ticket_text })
            .await
            .unwrap();
    }
    wait_until("paired", || {
        a.hub.read(|s| s.selected.is_some_and(|c| s.can_send(c)))
            && b.hub.read(|s| s.selected.is_some())
    })
    .await;
    let conv = a.hub.read(|s| s.selected.unwrap());
    let conv_b = b.hub.read(|s| s.selected.unwrap());
    a.tx.send(AppCommand::SendMessage {
        conversation: conv,
        text: MessageText::parse("lunch?".into()).unwrap(),
    })
    .await
    .unwrap();
    wait_until("B has it", || {
        b.hub
            .read(|s| s.timelines.get(&conv_b).is_some_and(|t| t.visible().count() == 1))
    })
    .await;
    let id = b
        .hub
        .read(|s| s.timelines[&conv_b].visible().next().unwrap().message_id);
    b.tx.send(AppCommand::React {
        conversation: conv_b,
        target: id,
        kind: 0,
        remove: false,
    })
    .await
    .unwrap();
    b.tx.send(AppCommand::SendReply {
        conversation: conv_b,
        to: id,
        text: MessageText::parse("yes".into()).unwrap(),
    })
    .await
    .unwrap();
    wait_until("A sees both", || {
        a.hub.read(|s| {
            s.timelines.get(&conv).is_some_and(|t| {
                t.reactions(id).0 == Some(0)
                    && t.visible().any(|e| {
                        matches!(&e.content, MessageContent::Reply { to, .. } if *to == id)
                    })
                    && t.visible().count() == 2
            })
        })
    })
    .await;
}
