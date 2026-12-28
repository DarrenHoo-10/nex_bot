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
fn allowed_private_hosts_parser_matches_legacy_rules() {
    use network::parse_allowed_private_hosts;
    assert_eq!(parse_allowed_private_hosts(""), Vec::<String>::new());
    assert_eq!(
        parse_allowed_private_hosts("  , \t\n "),
        Vec::<String>::new()
    );
    assert_eq!(
        parse_allowed_private_hosts(
            "Relay-B.Example.ORG., relay-a.example.org, relay-b.example.org\t\nRelay-A.Example.Org.."
        ),
        vec![
            "relay-a.example.org".to_owned(),
            "relay-b.example.org".to_owned(),
        ]
    );
    let long_host = format!("{}.example.org", "a".repeat(245));
    assert!(long_host.len() > 253);
    let rejected = [
        "localhost",
        "sub.localhost",
        "service.local",
        "service.internal",
        "router.home.arpa",
        "box.localdomain",
        "singlelabel",
        "127.0.0.1",
        "10.0.0.1",
        "8.8.8.8",
        "0177.0.0.1",
        "2130706433",
        "0x08080808",
        "::1",
        "[::1]",
        "2001:4860:4860::8888",
        "*.example.org",
        "https://relay.example.org",
        "relay.example.org:443",
        "relay.example.org/v1",
        "user@relay.example.org",
        &long_host,
    ]
    .join(", ");
    assert_eq!(parse_allowed_private_hosts(&rejected), Vec::<String>::new());
    assert_eq!(
        parse_allowed_private_hosts(&format!("{rejected}, valid-1.example.test.")),
        vec!["valid-1.example.test".to_owned()]
    );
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

#[test]
fn catalog_limits_discard_invalid_fields_and_rank_canonical_endpoints_first() {
    let scope = limits::Scope::parse(&json!({
        "provider":"openai","endpoint":"https://api.example.com/v1","model":"m"
    }))
    .unwrap();
    let model = json!({"tool_call":true,"modalities":{"input":["text"]},"limit":{"context":65536}});
    for output in [json!(-1), json!("32768"), Value::Null, json!(1.5)] {
        let mut other = model.clone();
        other["limit"]["output"] = output;
        let providers = limits::trim(json!({
            "a":{"models":{"m":model}},
            "b":{"models":{"m":other}}
        }))
        .unwrap();
        assert!(
            providers["b"]["models"]["m"]["limit"]
                .get("output")
                .is_none()
        );
        let result = limits::resolve(&json!({"providers":providers}), &scope, Manual::default());
        assert_eq!(result["status"], "matched");
        assert_eq!(result["contextWindow"], 65536);
    }
    let mut other = model.clone();
    other["limit"] = json!({"context":32768.0,"output":0});
    let providers = limits::trim(json!({
        "a":{"models":{"m":model}},
        "b":{"api":"https://API.Example.COM:443/v1///","models":{"m":other}},
        "c":{"api":"https://u:p@api.example.com/v1","models":{"m":model}},
        "d":{"api":"https://api.example.com/v1?x","models":{"m":model}},
        "e":{"api":"https://api.example.com/v1#","models":{"m":model}},
        "f":{"api":"http://api.example.com/v1","models":{"m":model}}
    }))
    .unwrap();
    assert_eq!(providers["b"]["api"], scope.endpoint);
    for id in ["c", "d", "e", "f"] {
        assert!(providers[id].get("api").is_none());
    }
    assert_eq!(
        providers["b"]["models"]["m"]["limit"],
        json!({"context":32768,"output":0})
    );
    let resolved = limits::resolve(&json!({"providers":providers}), &scope, Manual::default());
    assert_eq!(resolved["matched"], "b/m");
    assert_eq!(resolved["contextWindow"], 32768);
    assert_eq!(resolved["maxOutputTokens"], 32000);
}

#[test]
fn private_names_normalize_case_and_noncanonical_numbers() {
    let public = Network::Public { exceptions: vec![] };
    for host in [
        "LOCALHOST",
        "FOO.Local..",
        " Foo.INtErNaL. ",
        "0177.0.0.1..",
        "0X7f.0x1..",
        "2130706433..",
        "999.0.0.1..",
    ] {
        assert!(private_name(host), "{host}");
        assert!(endpoint(&json!(format!("https://{host}/")), &public, Purpose::Save).is_err());
    }
    for host in ["EXAMPLE.com.", "0x08080808..", "8.8.8.8", "134744072"] {
        assert!(!private_name(host), "{host}");
    }
}

#[test]
fn image_options_follow_the_trimmed_default_or_saved_model() {
    let bot = Bot {
        id: "b",
        connection: None,
        external: false,
    };
    for selection in [Value::Null, json!({"model":"  m  "})] {
        let c = serde_json::from_value(json!({
            "id":"default","workspace_id":"personal","owner_user_id":"local-owner","provider_id":"openai",
            "endpoint":"https://api.example.com","credential_ref":"k","ciphertext":"fixture",
            "default_model":" m ","status":"active","enabled":true,"is_default":true,
            "version":1,"display_name":"p","models_version":1,"options":{"m":{"imageInput":false}},
            "names":{},"image_models":[],"image_version":0,"selection":selection
        })).unwrap();
        let book = Book(vec![c]);
        let resolved = book.resolve(&bot, Use::Bot).unwrap();
        assert_eq!(resolved.selection.model, "m");
        assert!(!resolved.image_input);
    }
}
