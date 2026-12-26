use super::*;
use net::*;
#[test]
fn credentials_and_paths_are_disjoint() {
    assert_eq!(code_hash(&json!("abcD-34g5")), Some(sha("ABCD34G5")));
    assert!(authenticate("Bearer nbsig_a", false).is_err());
    assert!(authenticate("nbext_b", true).is_err());
    assert!(authenticate("Bearer nbext_a", true).is_err());
    assert!(authenticate("Bearer nbext_a", false).is_ok());
    assert_eq!(path("a /#中"), "a%20%2F%23%E4%B8%AD");
}
#[test]
fn exact_body_and_signed_bytes() {
    let p = Payload::Hold {
        lease_id: "x",
        lease_seq: 7,
        started_at: 3,
        device_id: "测试",
        max_sec: 660,
        idle_sec: 180,
    };
    let raw = serde_json::to_string(&p).expect("wire");
    assert_eq!(
        raw,
        r#"{"mode":"hold","leaseId":"x","leaseSeq":7,"startedAt":3,"deviceId":"测试","maxSec":660,"idleSec":180}"#
    );
    let signed = signature(b"fixture", 42, raw.as_bytes());
    assert_ne!(
        signed,
        signature(b"fixture", 42, raw.trim_end_matches('}').as_bytes())
    );
    let check = ring::hmac::sign(
        &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"fixture"),
        format!("42.{raw}").as_bytes(),
    );
    assert_eq!(signed, format!("t=42,v1={}", hex(check.as_ref())));
}
#[test]
fn public_destinations_and_credentials_are_checked_on_every_hop() {
    for host in [
        "127.0.0.1",
        "2130706433",
        "[::1]",
        "[::ffff:10.0.0.1]",
        "[2002:123::1]",
        "[2001:db8::1]",
        "example.local",
        "box.internal.",
        "localhost",
        "user@example.com",
        "169.254.169.254",
    ] {
        assert!(webhook(&json!(format!("https://{host}"))).is_err());
    }
    assert!(
        checked_dns(vec![
            "1.1.1.1".parse().expect("ip"),
            "::1".parse().expect("ip")
        ])
        .is_err()
    );
    let initial = address("https://a.example/", false).expect("ok");
    let mut args = json!({"headers":{"Authorization":"value","Accept":"text/plain"}});
    assert!(redirect(&initial, "http://a.example", false, 0, &mut args, 301).is_err());
    assert!(redirect(&initial, "https://b.example", true, 0, &mut args, 307).is_err());
    assert!(redirect(&initial, "https://127.0.0.1", false, 0, &mut args, 301).is_err());
    redirect(&initial, "https://b.example", false, 0, &mut args, 302).expect("next");
    assert_eq!(args["headers"], json!({"Accept":"text/plain"}));
    assert!(validate_fetch(&json!({"url":"https://a.example/sec_abcdefghijkl.key"})).is_err());
}
#[test]
fn mcp_catalog_matches_dispatch() {
    let mcp::Rpc::Immediate(Some(v)) =
        mcp::request(&json!({"id":1,"method":"tools/list"})).expect("tools")
    else {
        panic!("tools")
    };
    let catalog = v["result"]["tools"].as_array().expect("schema");
    assert_eq!(catalog.len(), 36);
    for item in catalog {
        let args = json!({"id":"i","book":"b","page":"p","chatId":"dm","botId":"b","taskId":"t","key":"k","deviceId":"d","secretId":"s","attachmentId":"a"});
        assert!(matches!(
            mcp::request(
                &json!({"method":"tools/call","params":{"name":item["name"],"arguments":args}})
            ),
            Ok(mcp::Rpc::Call(_))
        ))
    }
    assert!(matches!(
        mcp::request(&json!({"method":"notifications/initialized"})),
        Ok(mcp::Rpc::Immediate(None))
    ));
}
