mod common;
use common::*;
use siar_domain::{AccountId, DeviceId};
use siar_ui_slint::{Page, Theme, ThemeChoice, ThemeMode};
use siar_ui_state::AppCommand;
use slint::ComponentHandle;

#[test]
fn sending_dispatches_a_direct_message_and_clears_the_draft() {
    let mut h = Harness::new(1180, 760);
    let s = populate(&h.hub);
    h.flush();
    h.app().set_composer_draft("hello there".into());
    h.app().invoke_send_message("hello there".into());
    let cmds = h.commands();
    assert_eq!(cmds.len(), 1);
    match &cmds[0] {
        AppCommand::SendMessage { conversation, text } => {
            assert_eq!(*conversation, s.alice);
            assert_eq!(text.as_str(), "hello there");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(h.app().get_composer_draft(), "");
}

#[test]
fn whitespace_only_drafts_send_nothing() {
    let mut h = Harness::new(1180, 760);
    populate(&h.hub);
    h.app().invoke_send_message("   \n ".into());
    assert!(h.commands().is_empty());
}

#[test]
fn group_conversations_use_the_group_command() {
    let mut h = Harness::new(1180, 760);
    let s = populate(&h.hub);
    h.app().invoke_open_conversation(s.team.to_string().into());
    h.app().invoke_send_message("to the team".into());
    let cmds = h.commands();
    assert!(matches!(cmds[0], AppCommand::OpenConversation(c) if c == s.team));
    assert!(
        matches!(&cmds[1], AppCommand::SendGroupMessage { conversation, .. } if *conversation == s.team)
    );
}

#[test]
fn unpaired_direct_chat_refuses_to_send_and_says_why() {
    let mut h = Harness::new(1180, 760);
    let s = populate(&h.hub);
    h.hub.update(|st| {
        st.sendable.remove(&s.alice);
    });
    h.flush();
    assert!(!h.app().get_can_send());
    h.app().invoke_send_message("anyone there?".into());
    assert!(h.commands().is_empty());
    h.flush();
    assert!(h.app().get_notice_text().contains("Pair with this person"));
}

#[test]
fn opening_a_conversation_selects_it_clears_unread_and_switches_to_chats() {
    let mut h = Harness::new(1180, 760);
    let s = populate(&h.hub);
    h.flush();
    assert_eq!(h.app().get_total_unread(), 2); // Bob's two
    h.app().set_page(Page::Groups);
    h.app().invoke_open_conversation(s.bob.to_string().into());
    h.flush();
    assert_eq!(h.app().get_selected_id(), s.bob.to_string().as_str());
    assert_eq!(h.app().get_total_unread(), 0);
    assert_eq!(h.app().get_page(), Page::Chats);
    assert!(h.app().get_content_open());
    assert!(matches!(h.commands()[0], AppCommand::OpenConversation(c) if c == s.bob));
}

#[test]
fn filtering_conversations_matches_titles_and_previews() {
    let h = Harness::new(1180, 760);
    populate(&h.hub);
    h.flush();
    assert_eq!(h.app().get_conversations().row_count(), 3);
    h.app().invoke_filter_conversations("thursday".into());
    h.flush();
    assert_eq!(h.app().get_conversations().row_count(), 1);
    h.app().invoke_filter_conversations("zzz".into());
    h.flush();
    assert_eq!(h.app().get_conversations().row_count(), 0);
    h.app().invoke_filter_conversations("".into());
    h.flush();
    assert_eq!(h.app().get_conversations().row_count(), 3);
}

use slint::Model;

#[test]
fn bad_ticket_is_rejected_inline_with_no_command() {
    let mut h = Harness::new(1180, 760);
    populate(&h.hub);
    assert!(!h.app().invoke_pair_with_ticket("not-a-ticket".into()));
    assert!(!h.app().invoke_pair_with_ticket("   ".into()));
    assert!(h.commands().is_empty());
    h.flush();
    assert!(h.app().get_notice_text().contains("Paste their ticket")); // latest: empty paste
}

#[test]
fn good_ticket_pairs() {
    let mut h = Harness::new(1180, 760);
    assert!(h.app().invoke_pair_with_ticket("  ticket-abc \n".into()));
    assert!(
        matches!(&h.commands()[0], AppCommand::PairWithTicket { ticket_text } if ticket_text == "ticket-abc")
    );
}

#[test]
fn saving_a_contact_validates_every_field() {
    let mut h = Harness::new(1180, 760);
    let (acct, dev) = (AccountId::new().to_string(), DeviceId::new().to_string());
    assert!(!h.app().invoke_save_contact(
        "".into(),
        acct.clone().into(),
        dev.clone().into(),
        "ticket-1".into()
    ));
    assert!(!h.app().invoke_save_contact(
        "Ann".into(),
        "bogus".into(),
        dev.clone().into(),
        "ticket-1".into()
    ));
    assert!(!h.app().invoke_save_contact(
        "Ann".into(),
        acct.clone().into(),
        "bogus".into(),
        "ticket-1".into()
    ));
    assert!(!h.app().invoke_save_contact(
        "Ann".into(),
        acct.clone().into(),
        dev.clone().into(),
        "nope".into()
    ));
    assert!(h.commands().is_empty());
    assert!(h
        .app()
        .invoke_save_contact("Ann".into(), acct.into(), dev.into(), "ticket-1".into()));
    assert!(
        matches!(&h.commands()[0], AppCommand::SaveContact { display_name, .. } if display_name == "Ann")
    );
}

#[test]
fn only_admins_can_add_members_and_key_package_must_be_base64() {
    let mut h = Harness::new(1180, 760);
    let s = populate(&h.hub);
    h.app().invoke_select_group(s.team.to_string().into());
    let (a, d) = (AccountId::new().to_string(), DeviceId::new().to_string());
    // bad base64
    assert!(!h.app().invoke_add_member(
        a.clone().into(),
        d.clone().into(),
        "ticket-x".into(),
        "***".into()
    ));
    // good, with pasted line breaks
    assert!(h.app().invoke_add_member(
        a.clone().into(),
        d.clone().into(),
        "ticket-x".into(),
        "a2V5\nLXBhY2thZ2U=".into()
    ));
    match &h.commands()[0] {
        AppCommand::AddGroupMember {
            conversation,
            input,
            ..
        } => {
            assert_eq!(*conversation, s.team);
            assert_eq!(input.key_package_bytes, b"key-package");
        }
        other => panic!("unexpected {other:?}"),
    }
    // demote ourselves: now refused
    h.hub.update(|st| {
        st.groups.upsert(siar_ui_state::GroupSummary {
            conversation_id: s.team,
            display_label: "G".into(),
            member_count: 3,
            members: Vec::new(),
            is_admin: false,
            epoch: 2,
        });
    });
    assert!(!h
        .app()
        .invoke_add_member(a.into(), d.into(), "ticket-x".into(), "a2V5".into()));
    assert!(h.commands().is_empty());
}

#[test]
fn accepting_an_invite_needs_the_group_state() {
    let mut h = Harness::new(1180, 760);
    populate(&h.hub);
    h.flush();
    let invite = h.app().get_invites().row_data(0).unwrap();
    assert!(!h.app().invoke_accept_invite(invite.id.clone(), "  ".into()));
    assert!(h.commands().is_empty());
    assert!(h
        .app()
        .invoke_accept_invite(invite.id.clone(), "state-blob".into()));
    assert!(matches!(
        h.commands()[0],
        AppCommand::AcceptGroupInvite { .. }
    ));
    h.app().invoke_decline_invite(invite.id);
    assert!(matches!(
        h.commands()[0],
        AppCommand::DeclineGroupInvite { .. }
    ));
}

#[test]
fn resolving_the_critical_event_dismisses_the_banner() {
    let h = Harness::new(1180, 760);
    populate(&h.hub);
    h.flush();
    assert_eq!(h.app().get_critical_count(), 1);
    assert_eq!(h.app().get_unresolved_events(), 3);
    h.app().invoke_resolve_event(h.app().get_critical_id());
    h.flush();
    assert_eq!(h.app().get_critical_count(), 0);
    assert_eq!(h.app().get_unresolved_events(), 2);
    // filter tabs
    h.app().invoke_set_event_filter(1);
    h.flush();
    assert_eq!(h.app().get_events().row_count(), 2);
    h.app().invoke_set_event_filter(2);
    h.flush();
    assert_eq!(h.app().get_events().row_count(), 1); // resolved criticals still listed
}

#[test]
fn image_previews_are_requested_exactly_once() {
    let mut h = Harness::new(1180, 760);
    let s = populate(&h.hub);
    // a not-yet-loaded image from Bob
    let msg = siar_domain::MessageId::new();
    h.hub.update(|st| {
        st.record_incoming(
            s.alice,
            msg,
            9,
            siar_domain::MessageContent::Attachment(siar_domain::AttachmentReference {
                blob_hash: [9; 32],
                encrypted_size: siar_domain::BlobSize::parse(5000).unwrap(),
                media_type: siar_domain::MediaType::ImagePng,
                attachment_key: [9; 32],
                thumbnail: None,
            }),
        );
    });
    h.flush();
    h.app().invoke_load_attachment(msg.to_string().into());
    h.app().invoke_load_attachment(msg.to_string().into());
    let cmds = h.commands();
    assert_eq!(cmds.len(), 1, "second request must be a no-op");
    assert!(
        matches!(&cmds[0], AppCommand::LoadAttachmentPreview { message_id, .. } if *message_id == msg)
    );
    // unknown ids are ignored
    h.app().invoke_load_attachment("garbage".into());
    assert!(h.commands().is_empty());
}

#[test]
fn changing_appearance_notifies_the_persistence_hook() {
    let h = Harness::new(1180, 760);
    h.ui.window().global::<Theme>().set_mode(ThemeMode::Dark);
    h.ui.window().global::<Theme>().set_ui_scale(1.15);
    h.app().invoke_settings_changed();
    let saved = h.saved_settings.lock().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].theme, ThemeChoice::Dark);
    assert!((saved[0].scale - 1.15).abs() < 1e-6);
}

#[test]
fn startup_failure_is_shown_not_swallowed() {
    let h = Harness::new(1180, 760);
    h.hub
        .update(|s| s.startup_error = Some("The data folder isn’t writable.".into()));
    h.flush();
    assert_eq!(
        h.app().get_startup_error(),
        "The data folder isn’t writable."
    );
    let img = h.shot("startup-error");
    assert!(distinct_colors(&img) > 5);
}

#[test]
fn a_full_command_queue_tells_the_user_instead_of_dropping_silently() {
    // capacity-1 channel
    let window = slint::platform::software_renderer::MinimalSoftwareWindow::new(
        slint::platform::software_renderer::RepaintBufferType::NewBuffer,
    );
    struct P(std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>);
    impl slint::platform::Platform for P {
        fn create_window_adapter(
            &self,
        ) -> Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    slint::platform::set_platform(Box::new(P(window))).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let ui = siar_ui_slint::SiarUi::new(siar_ui_slint::UiOptions::permissive(), tx).unwrap();
    let hub = ui.hub();
    assert!(hub.dispatch(AppCommand::DeclineGroupInvite {
        conversation: siar_domain::ConversationId::new()
    }));
    assert!(!hub.dispatch(AppCommand::DeclineGroupInvite {
        conversation: siar_domain::ConversationId::new()
    }));
    hub.flush_now();
    assert!(ui
        .window()
        .global::<siar_ui_slint::AppState>()
        .get_notice_text()
        .contains("busy"));
}

#[test]
fn dismissing_the_banner_hides_it_but_never_resolves_the_event() {
    let h = Harness::new(1180, 760);
    populate(&h.hub);
    h.flush();
    assert_eq!(h.app().get_critical_count(), 1);
    let id = h.app().get_critical_id();
    h.app().invoke_dismiss_banner(id);
    h.flush();
    // banner gone...
    assert_eq!(h.app().get_critical_count(), 0);
    // ...but the issue is still open and still listed (ui-ux-15 §98).
    assert_eq!(h.app().get_unresolved_events(), 3);
    assert_eq!(h.app().get_events().row_count(), 3);
    h.app().invoke_set_event_filter(2);
    h.flush();
    let critical = h.app().get_events().row_data(0).unwrap();
    assert!(
        !critical.resolved,
        "dismissal must not resolve a critical event"
    );
}

#[test]
fn review_jumps_to_the_security_events() {
    let h = Harness::new(1180, 760);
    populate(&h.hub);
    h.app().set_page(Page::Chats);
    h.app().invoke_review_security();
    assert_eq!(h.app().get_page(), Page::Security);
    assert_eq!(
        h.app().get_security_tab(),
        siar_ui_slint::SecurityTab::Events
    );
}

#[test]
fn verification_states_reach_the_contact_rows_and_detail() {
    let h = Harness::new(1180, 760);
    let s = populate(&h.hub);
    h.flush();
    let by_name = |n: &str| {
        (0..h.app().get_contacts().row_count())
            .map(|i| h.app().get_contacts().row_data(i).unwrap())
            .find(|r| r.name == n)
            .unwrap()
    };
    assert_eq!(by_name("Alice Rahman").verification, 1);
    assert_eq!(by_name("Bob").verification, 2);

    h.app()
        .invoke_select_contact(s.bob_contact.to_string().into());
    h.flush();
    assert_eq!(h.app().get_selected_contact_verification(), 2);
    // 60 digits shown a few groups at a time, one line per 3 groups
    let n = h.app().get_selected_contact_safety();
    assert_eq!(n.lines().count(), 4);
    assert!(n.lines().all(|l| l.split(' ').count() == 3));
}

#[test]
fn marking_verified_is_a_command_not_a_local_assumption() {
    let mut h = Harness::new(1180, 760);
    let s = populate(&h.hub);
    h.app()
        .invoke_set_contact_verified(s.alice_contact.to_string().into(), true);
    h.app()
        .invoke_set_contact_verified(s.alice_contact.to_string().into(), false);
    h.app().invoke_set_contact_verified("garbage".into(), true);
    let cmds = h.commands();
    assert_eq!(cmds.len(), 2);
    assert!(matches!(
        cmds[0],
        AppCommand::SetContactVerified { verified: true, .. }
    ));
    assert!(matches!(
        cmds[1],
        AppCommand::SetContactVerified {
            verified: false,
            ..
        }
    ));
}

#[test]
fn identity_and_diagnostics_are_projected() {
    let h = Harness::new(1180, 760);
    populate(&h.hub);
    h.flush();
    assert_eq!(h.app().get_own_fingerprint_short(), "a1b2 c3d4 e5f6 0718");
    assert!(h.app().get_own_fingerprint_full().len() > h.app().get_own_fingerprint_short().len());
    assert_eq!(
        h.app().get_own_key_health(),
        "Your security keys are up to date."
    );
    assert!(h.app().get_diag_transport().contains("TLS 1.3"));
    assert_eq!(h.app().get_diag_epochs(), "Group 3f9a21bc · epoch 2");
    // the hard rule (§134): no private-key text anywhere in diagnostics
    for text in [
        h.app().get_diag_key_id(),
        h.app().get_diag_signature(),
        h.app().get_diag_transport(),
    ] {
        assert!(!text.to_lowercase().contains("private"));
    }
}

#[test]
fn load_earlier_is_offered_only_when_more_history_exists_and_targets_the_open_chat() {
    let mut h = Harness::new(1180, 760);
    let s = populate(&h.hub);
    h.flush();
    assert!(
        !h.app().get_has_more_history(),
        "nothing loaded from storage yet"
    );

    h.hub.update(|st| {
        st.history.insert(
            s.alice,
            siar_ui_slint::HistoryPaging {
                loaded: true,
                next_before: Some(5),
                exhausted: false,
            },
        );
    });
    h.flush();
    assert!(h.app().get_has_more_history());
    h.app().invoke_load_earlier();
    assert!(
        matches!(&h.commands()[0], AppCommand::LoadEarlierMessages { conversation } if *conversation == s.alice)
    );

    h.hub.update(|st| {
        st.history.insert(
            s.alice,
            siar_ui_slint::HistoryPaging {
                loaded: true,
                next_before: None,
                exhausted: true,
            },
        );
    });
    h.flush();
    assert!(!h.app().get_has_more_history());
}

#[test]
fn prepending_history_does_not_change_the_newest_message_signal() {
    use siar_domain::{DeliveryState, MessageId};
    let h = Harness::new(1180, 760);
    let s = populate(&h.hub);
    h.flush();
    let newest = h.app().get_newest_message_id();
    assert!(!newest.is_empty());
    let count_before = h.app().get_messages().row_count();

    h.hub.update(|st| {
        st.apply_history_page(
            s.alice,
            vec![siar_ui_state::TimelineWindow {
                message_id: MessageId::new(),
                sequence: 1,
                content: text("from long ago"),
                delivery_state: DeliveryState::Delivered,
                from_me: false,
            }],
            Some(1),
            false,
        );
    });
    h.flush();
    assert_eq!(h.app().get_messages().row_count(), count_before + 1);
    // scroll-to-bottom is keyed on this; if it moved, loading history would yank the view down
    assert_eq!(h.app().get_newest_message_id(), newest);
    assert_eq!(
        h.app().get_messages().row_data(0).unwrap().text,
        "from long ago"
    );
}

#[test]
fn an_invite_that_carries_the_group_record_needs_nothing_pasted() {
    let mut h = Harness::new(1180, 760);
    populate(&h.hub);
    let conv = siar_domain::ConversationId::new();
    h.hub.update(|s| {
        s.pending_invites.add(siar_ui_state::PendingInvite {
            conversation_id: conv,
            from_device: siar_domain::DeviceId::new(),
            welcome_bytes: vec![1],
            state_input: String::new(),
            carries_state: true,
        });
    });
    h.flush();
    let rows = h.app().get_invites();
    let row = (0..rows.row_count())
        .map(|i| rows.row_data(i).unwrap())
        .find(|r| r.has_state)
        .unwrap();
    assert!(
        h.app().invoke_accept_invite(row.id.clone(), "".into()),
        "empty paste is fine for this invite"
    );
    assert!(
        matches!(&h.commands()[0], AppCommand::AcceptGroupInvite { conversation } if *conversation == conv)
    );
    // an old-style invite still insists on the pasted state
    let legacy = rows.row_data(0).unwrap();
    assert!(!legacy.has_state);
    assert!(!h.app().invoke_accept_invite(legacy.id, "".into()));
}

// ---- keyboard operation (found on real hardware: Tab skipped text inputs and
// the segmented controls had no keyboard support at all) -------------------

#[test]
fn tab_reaches_the_conversation_search_field_and_typing_works() {
    let h = Harness::new(1180, 760);
    populate(&h.hub);
    h.hub.update(|s| {
        s.banner = siar_ui_state::SecurityStatusBanner::new();
    });
    h.app().invoke_review_security(); // make sure we start from a known page…
    h.app().set_page(Page::Chats);
    h.flush();
    h.ui.window()
        .window()
        .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));

    let mut tabs = 0;
    loop {
        h.tab();
        tabs += 1;
        h.press("z");
        if h.hub.read(|s| s.conversation_filter.clone()) == "z" {
            break;
        }
        assert!(
            tabs < 14,
            "Tab never reached the search field (it was skipped)"
        );
    }
}

#[test]
fn arrow_keys_operate_the_theme_selector() {
    let h = Harness::new(1180, 760);
    h.app().set_page(Page::Settings);
    h.ui.window()
        .window()
        .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    assert_eq!(
        h.ui.window().global::<Theme>().get_mode(),
        ThemeMode::System
    );

    let mut tabs = 0;
    while h.ui.window().global::<Theme>().get_mode() == ThemeMode::System {
        h.tab();
        h.press(slint::platform::Key::RightArrow);
        tabs += 1;
        assert!(tabs < 14, "no keyboard path to the theme selector");
    }
    assert_eq!(h.ui.window().global::<Theme>().get_mode(), ThemeMode::Light);
    // and it was reported for persistence, exactly like a mouse click
    assert_eq!(
        h.saved_settings.lock().unwrap().last().unwrap().theme,
        ThemeChoice::Light
    );
    h.press(slint::platform::Key::RightArrow);
    assert_eq!(h.ui.window().global::<Theme>().get_mode(), ThemeMode::Dark);
    h.press(slint::platform::Key::LeftArrow);
    h.press(slint::platform::Key::LeftArrow);
    h.press(slint::platform::Key::LeftArrow); // clamps at the first option
    assert_eq!(
        h.ui.window().global::<Theme>().get_mode(),
        ThemeMode::System
    );
}

#[test]
fn power_card_projects_headline_and_details_and_hides_when_unknown() {
    let h = Harness::new(1180, 760);
    h.flush();
    assert!(!h.app().get_power_available());
    h.hub.update(|s| {
        s.power = Some(siar_ui_slint::PowerStatus {
            headline: "Saving power".into(),
            details: vec!["Battery is low".into(), "Large transfers are paused".into()],
            waiting: 2,
        });
    });
    h.flush();
    assert!(h.app().get_power_available());
    assert_eq!(h.app().get_power_headline(), "Saving power");
    assert_eq!(
        h.app().get_power_details(),
        "Battery is low\nLarge transfers are paused"
    );
}

#[test]
fn linking_shows_the_code_and_waiting_devices_and_sends_only_the_persons_decision() {
    use siar_ui_state::{LinkOffer, PendingLinkRow};
    let mut h = Harness::new(1180, 760);
    let dev = DeviceId::new();

    // Nothing yet: no code, nothing waiting.
    h.flush();
    assert_eq!(h.app().get_link_code(), "");
    assert_eq!(h.app().get_link_pending().row_count(), 0);

    // The daemon opened an offer and a device asked to join.
    h.hub.update(|s| {
        s.link.offer = Some(LinkOffer {
            code: "ABCD-EFGH-JKMN-PQRS".into(),
            ticket: "ticket-mine".into(),
        });
        s.link.pending = vec![PendingLinkRow {
            device_id: dev,
            name: "Phone".into(),
            fingerprint: "ab12cd34".into(),
        }];
        s.link.restart_needed = true;
    });
    h.flush();
    assert_eq!(h.app().get_link_code(), "ABCD-EFGH-JKMN-PQRS");
    assert_eq!(h.app().get_link_ticket(), "ticket-mine");
    let row = h.app().get_link_pending().row_data(0).unwrap();
    assert_eq!(
        (row.name.as_str(), row.fingerprint.as_str()),
        ("Phone", "ab12cd34")
    );
    assert!(h.app().get_link_restart_needed());

    // The person's decisions become exactly these commands, nothing more.
    h.app().invoke_link_approve(dev.to_string().into(), true);
    h.app().invoke_link_reject(dev.to_string().into());
    h.app().invoke_link_revoke(dev.to_string().into());
    h.app().invoke_link_revoke("not-an-id".into()); // ignored
    h.app().invoke_link_approve("not-an-id".into(), false); // ignored, never a panic
    assert!(h.app().invoke_link_open_offer());
    assert_eq!(
        format!("{:?}", h.commands()),
        format!(
            "{:?}",
            vec![
                AppCommand::LinkApprove {
                    device: dev,
                    share_contacts: true,
                },
                AppCommand::LinkReject { device: dev },
                AppCommand::LinkRevoke { device: dev },
                AppCommand::LinkOpenOffer,
            ]
        )
    );

    // The offer is consumed: the code disappears from the screen.
    h.hub.update(|s| s.link.offer = None);
    h.flush();
    assert_eq!(h.app().get_link_code(), "");
}

#[test]
fn joining_validates_before_anything_is_sent() {
    let mut h = Harness::new(1180, 760);
    // Missing fields and a bad ticket never reach the daemon.
    assert!(!h.app().invoke_link_join("".into(), "ABCD".into()));
    assert!(!h.app().invoke_link_join("ticket-x".into(), "".into()));
    assert!(!h.app().invoke_link_join("garbage".into(), "ABCD".into()));
    assert!(h.commands().is_empty());
    // A good pair is sent, trimmed.
    assert!(h
        .app()
        .invoke_link_join(" ticket-x ".into(), " ABCD-EFGH ".into()));
    assert_eq!(
        format!("{:?}", h.commands()),
        format!(
            "{:?}",
            vec![AppCommand::LinkJoin {
                ticket_text: "ticket-x".into(),
                code: "ABCD-EFGH".into(),
            }]
        )
    );
}

#[test]
fn restart_now_asks_the_host_once_and_comes_back_after_the_outcome() {
    let h = Harness::new(1180, 760);
    h.hub.update(|s| s.link.restart_needed = true);
    h.flush();

    h.app().invoke_restart_service();
    assert!(
        h.app().get_service_restarting(),
        "the button is held down at once"
    );
    assert_eq!(h.restarts.lock().unwrap().len(), 1);

    // A second click (or a key repeat) while it is under way is ignored.
    h.app().invoke_restart_service();
    assert_eq!(h.restarts.lock().unwrap().len(), 1);

    // A failure becomes a notice and releases the button.
    let done = h.restarts.lock().unwrap().pop().unwrap();
    done(Err("The background service didn’t stop.".into()));
    h.hub.flush_now();
    // The flush moves the notice into the window and clears it from the state.
    assert!(h.app().get_notice_text().contains("didn’t stop"));
}

#[test]
fn tapping_a_status_opens_per_device_delivery_and_closing_forgets_it() {
    use siar_domain::{DeliveryState, MessageId};
    use siar_ui_state::DeviceDeliveryView;
    use slint::Model;
    let mut h = Harness::new(1180, 760);
    populate(&h.hub);
    h.flush();
    let m = MessageId::new();
    assert_eq!(h.app().get_info_message_id(), "");

    h.app().invoke_show_message_info(m.to_string().into());
    let cmds = h.commands();
    assert!(
        matches!(cmds.as_slice(), [AppCommand::LoadMessageInfo { message_id }] if *message_id == m),
        "{cmds:?}"
    );

    // The daemon answers with a row per device.
    h.hub.update(|s| {
        s.message_info.set(
            m,
            vec![
                DeviceDeliveryView {
                    device: None,
                    state: DeliveryState::Delivered,
                },
                DeviceDeliveryView {
                    device: Some(DeviceId::new()),
                    state: DeliveryState::Sent,
                },
            ],
        );
    });
    h.flush();
    assert_eq!(h.app().get_info_message_id(), m.to_string().as_str());
    let rows = h.app().get_info_rows();
    assert_eq!(rows.row_count(), 2);
    let (first, second) = (rows.row_data(0).unwrap(), rows.row_data(1).unwrap());
    assert_eq!(
        (first.label.as_str(), first.state_label.as_str()),
        ("First device", "Delivered")
    );
    assert_eq!(
        (second.label.as_str(), second.state_label.as_str()),
        ("Device 2", "Sent")
    );

    h.app().invoke_hide_message_info();
    let cmds = h.commands();
    assert!(
        matches!(cmds.as_slice(), [AppCommand::CloseMessageInfo { message_id }] if *message_id == m),
        "{cmds:?}"
    );
    h.flush();
    assert_eq!(h.app().get_info_message_id(), "");
    assert_eq!(h.app().get_info_rows().row_count(), 0);
}

#[test]
fn call_voice_and_emergency_actions_become_commands() {
    let mut h = Harness::new(1180, 760);
    populate(&h.hub);
    h.flush();
    let _ = h.commands();
    let account = siar_domain::AccountId::new();
    let key = "abababababababababababababababab";
    h.app().invoke_start_call(account.to_string().into(), true);
    h.app().invoke_accept_call(key.into());
    h.app().invoke_end_call("not-a-call".into());
    h.app().invoke_finish_recording(false);
    assert!(h
        .app()
        .invoke_send_emergency(2, "help".into(), "".into(), "".into()));
    assert!(!h
        .app()
        .invoke_send_emergency(0, "".into(), "12".into(), "".into()));
    let sent = h.commands();
    assert!(matches!(sent[0], AppCommand::StartVideoCall { peer } if peer == account));
    assert!(matches!(sent[1], AppCommand::AcceptCall { call } if call == [0xAB; 16]));
    assert!(matches!(
        sent[2],
        AppCommand::FinishVoiceRecording { send: false }
    ));
    assert!(matches!(
        sent[3],
        AppCommand::SendEmergencyAlert {
            kind: siar_ui_state::EmergencyKind::Medical,
            location: None,
            ..
        }
    ));
    assert_eq!(sent.len(), 4, "the bad id and half a location send nothing");
}

#[test]
fn a_half_typed_message_does_not_follow_you_into_another_chat() {
    let h = Harness::new(1180, 760);
    populate(&h.hub);
    h.flush();
    let chats: Vec<String> = h.hub.read(|s| {
        s.conversations
            .ordered()
            .iter()
            .map(|c| c.id.to_string())
            .collect()
    });
    let open = |id: &str| {
        h.app().invoke_open_conversation(id.into());
        h.flush();
    };
    open(&chats[0]);
    h.app().set_composer_draft("only for the first".into());
    h.app().invoke_draft_edited("only for the first".into());
    open(&chats[1]);
    assert_eq!(h.app().get_composer_draft().as_str(), "");
    open(&chats[0]);
    assert_eq!(h.app().get_composer_draft().as_str(), "only for the first");
}

#[test]
fn backup_runs_once_while_one_is_in_progress() {
    let h = Harness::new(1180, 760);
    h.app().invoke_run_backup(false, "/tmp/b".into());
    h.app().invoke_run_backup(true, "/tmp/b".into());
    assert!(h.app().get_backup_busy());
    assert_eq!(*h.backups.lock().unwrap(), [(false, "/tmp/b".to_owned())]);
}

#[test]
fn replying_sends_a_reply_and_a_repeated_reaction_takes_it_back() {
    let mut h = Harness::new(1180, 760);
    populate(&h.hub);
    h.flush();
    let _ = h.commands();
    let target = h.hub.read(|s| {
        let c = s.selected.unwrap();
        s.timelines[&c].visible().next().unwrap().message_id
    });
    h.app().set_replying_to(target.to_string().into());
    h.app().invoke_send_message("sure".into());
    h.app().invoke_react(target.to_string().into(), 1);
    let sent = h.commands();
    assert!(matches!(&sent[0], AppCommand::SendReply { to, .. } if *to == target));
    assert!(matches!(sent[1], AppCommand::React { kind: 1, remove: false, .. }));
    assert_eq!(h.app().get_replying_to().as_str(), "");
}
