use super::*;
use network::{Network, Purpose, endpoint, private_name};
use serde_json::json;

#[test]
fn original_node_selections() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../../../../../fixtures/D15/selection.json")).unwrap();
    assert_eq!(cases.len(), 96);
    for case in cases {
        let make = |id: &str, host: &str, default: &str| {
            let second = id == "second";
            let selection = if second && !case["saved"].is_null() {
                json!({"model":"chosen","reasoning":case["saved"]})
            } else {
                Value::Null
            };
            serde_json::from_value(json!({"id":id,"workspace_id":"personal","owner_user_id":"local-owner","provider_id":"openai",
        "endpoint":format!("https://{host}.example"),"credential_ref":"k","ciphertext":"fixture","default_model":default,
        "status":"active","enabled":id!="disabled","is_default":id=="default","version":1,"display_name":host,
        "models":if second{json!(["chat","chosen"])}else{Value::Null},"models_version":1,"options":{},"names":{},"image_models":[],"image_version":0,"selection":selection})).unwrap()
        };
        let book = Book(vec![
            make("default", "main", "main"),
            make("second", "second", "other"),
            make("disabled", "old", "old"),
        ]);
        let bot = Bot {
            id: "b",
            connection: case["assigned"].as_str(),
            external: false,
        };
        let input = &case["input"];
        let source = if input.is_null() {
            Use::Bot
        } else if input["botDefault"] == true {
            Use::Saved(input)
        } else {
            Use::Input(input)
        };
        let actual = match book.resolve(&bot, source) {
            Ok(s) => json!(s.selection),
            Err(CoreError::Legacy { message, .. }) => json!(message),
            _ => panic!("unexpected error"),
        };
        assert_eq!(actual, case["expected"], "case {case}");
    }
}
#[test]
fn addresses_match_legacy_modes() {
    let public = Network::Public {
        exceptions: vec!["example.org".into()],
    };
    for host in [
        "localhost",
        "local",
        "a.internal",
        "a.home.arpa",
        "host.localdomain",
        "192.0.2.1",
        "100.64.0.1",
        "[::ffff:127.0.0.1]",
        "[2001:db8::1]",
        "[2002::1]",
        "[::1]",
    ] {
        assert!(private_name(host))
    }
    for raw in [
        "https://0177.0.0.1",
        "https://2130706433",
        "http://example.org",
        "http://localhost:123",
        "https://a.test/?a",
        "https://a:pass@a.test",
        "https://169.254.1.1",
        "https://x.local.",
    ] {
        assert!(endpoint(&json!(raw), &public, Purpose::Save).is_err());
    }
    assert_eq!(
        endpoint(
            &json!("https://EXAMPLE.org:443/v1/"),
            &public,
            Purpose::Save
        )
        .unwrap(),
        "https://example.org/v1"
    );
    assert!(endpoint(&json!("https://10.0.0.1"), &Network::Local, Purpose::Save).is_ok());
    assert!(endpoint(&json!("http://10.0.0.1"), &Network::Local, Purpose::Save).is_err());
}
#[test]
fn limits_rank_preserve_budget_and_ignore_invalid_updates() {
    let scope = limits::Scope::parse(
        &json!({"provider":"openai","endpoint":"https://test.example","model":"m"}),
    )
    .unwrap();
    let mut doc = json!({"providers":{"a":{"models":{"m":{"limit":{"context":64000,"output":2000}}}},"b":{"models":{"m":{"limit":{"context":32000}}}}}});
    assert_eq!(
        limits::resolve(&doc, &scope, Manual::default())["status"],
        "ambiguous"
    );
    doc["providers"]["a"]["api"] = json!("https://test.example/");
    let custom =
        limits::overrides(&json!({"contextBudget":"20000"}), Manual::default(), true).unwrap();
    let resolved = limits::resolve(&doc, &scope, custom);
    assert_eq!(resolved["matched"], "a/m");
    assert_eq!(resolved["contextBudget"], 20000);
    assert_eq!(resolved["maxOutputTokens"], 2000);
    assert!(limits::overrides(&json!({"contextWindow":1023}), custom, true).is_err());
    assert_eq!(limits::input_budget(256000, 32000), 204800);
    assert_eq!(limits::working(1024, 1024, None), 1);
    assert!(limits::trim(json!({})).is_none());
}
