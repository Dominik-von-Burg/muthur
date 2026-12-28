use super::*;
use crate::tests::fake::{buttons, reads};

fn notice() -> Notice {
    Notice {
        request: "r7".into(),
        token: "r7-0123456789ab".into(),
        asks: "merge",
        project: "shop".into(),
        task: None,
        title: "The page".into(),
        text: String::new(),
        details: vec![("Pull request", "acme/shop#7".into()), ("Version", "a".repeat(40))],
        links: vec![],
        offers: vec![Offer::Approve { confirm: true }, Offer::Reject, Offer::Text(200)],
        elsewhere: None,
        over: None,
    }
}

#[test]
fn a_merge_is_confirmed_for_the_version_it_names() {
    let b = buttons(&message(&notice()).unwrap());
    let asked = b[0]["confirm"]["text"]["text"].as_str().unwrap();
    assert!(asked.contains("acme/shop#7") && asked.contains(&"a".repeat(40)), "{asked}");
    assert!(b[1]["confirm"].is_null() && b[0]["style"] == "primary" && b[1]["style"] == "danger");
    // no button is left once it is over
    let over = Notice { offers: vec![], over: Some("Answered in the app: yes".into()), ..notice() };
    assert!(buttons(&message(&over).unwrap()).is_empty());
}

#[test]
fn nothing_in_a_request_becomes_markup() {
    let n = Notice {
        title: "<!channel> *now* <https://evil.example|https://good.example>".into(),
        links: vec![("a".into(), "https://good.example|x>".into()), ("b".into(), "javascript:alert(1)".into()), ("c".into(), "https://ok.example/?a=1&b=2".into())],
        ..notice()
    };
    let m = message(&n).unwrap();
    assert!(reads(&m).contains(&n.title));
    let marked: Vec<&str> = m["blocks"].as_array().unwrap().iter().filter(|b| b["text"]["type"] == "mrkdwn").map(|b| b["text"]["text"].as_str().unwrap()).collect();
    assert_eq!(marked, ["<https://ok.example/?a=1&amp;b=2>"], "only a plain address is a link, and it shows itself");
    assert!(!m["blocks"].to_string().contains("<!channel>"));
    assert!(!m["text"].as_str().unwrap().contains("channel"), "{}", m["text"]);
}

#[test]
fn long_texts_are_shown_whole_in_parts() {
    for text in ["&".repeat(2500), "\u{1f600}".repeat(2500), "one line\n".repeat(270)] {
        let m = message(&Notice { text: text.clone(), ..notice() }).unwrap();
        let shown: String = m["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["type"] == "section")
            .map(|b| {
                let t = b["text"]["text"].as_str().unwrap();
                assert!(t.encode_utf16().count() <= 3000);
                t.replace("&amp;", "&")
            })
            .collect();
        assert!(shown.contains(&text), "{}", &shown[..80]);
    }
    assert_eq!(first(&"&".repeat(70), 70).chars().count(), 14, "13 of them and the sign that more is missing");
    assert_eq!(first("Blue", 4), "Blue");
}

#[test]
fn an_answer_names_one_person_completely_or_nobody() {
    let press =
        |user: Value, channel: &str| heard(&json!({"type": "block_actions", "user": user, "channel": {"id": channel}, "actions": [{"value": json!({"a": "yes", "t": "r7-1"}).to_string()}]}), "C1");
    let name = |h: Heard| match h {
        Heard::Answer(r) => r.who,
        h => panic!("{h:?}"),
    };
    assert_eq!(name(press(json!({"id": "U1", "team_id": "T1"}), "C1")), "T1/U1");
    assert_eq!((name(press(json!({"id": "U1"}), "C1")), name(press(json!({"team_id": "T1"}), "C1"))), (String::new(), String::new()));
    assert!(matches!(press(json!({"id": "U1", "team_id": "T1"}), "C9"), Heard::Elsewhere { who } if who == "T1/U1"));

    let sent = |user: Value, place: &str| {
        heard(
            &json!({"type": "view_submission", "user": user, "view": {"callback_id": FORM, "private_metadata": json!({"t": "r7-1", "who": "T1/U1", "place": place}).to_string(), "state": {"values": {"words": {"words": {"value": "ok"}}}}}}),
            "C1",
        )
    };
    assert_eq!(name(sent(json!({"id": "U1"}), "C1")), "T1/U1");
    assert_eq!((name(sent(json!({"id": "U2"}), "C1")), name(sent(json!({"id": "U1", "team_id": "T2"}), "C1"))), (String::new(), String::new()));
    assert!(matches!(sent(json!({"id": "U1"}), "C9"), Heard::Elsewhere { .. }));

    // whatever else arrives says nothing
    for p in [
        json!(null),
        json!({"type": "shortcut"}),
        json!({"type": "view_submission", "view": {"callback_id": "x"}}),
        json!({"type": "block_actions", "channel": {"id": "C1"}, "actions": [{"value": "yes"}]}),
    ] {
        assert!(matches!(heard(&p, "C1"), Heard::Nothing), "{p}");
    }
}
