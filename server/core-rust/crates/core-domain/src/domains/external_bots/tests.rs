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
fn signup_slot_external_bot_pairing_and_tokens_preserve_full_entropy_and_outer_prefixes() {
    let raw_code = "ABCD-2345";
    let slotted_code = crate::site::account::pairing_for(raw_code.into(), true, Some("0001"))
        .expect("slot pairing");
    assert_eq!(slotted_code, "NXC2-0001-ABCD-2345");
    assert_eq!(
        code_hash(&json!(slotted_code)),
        Some(sha("NXC20001ABCD2345"))
    );
    assert_eq!(
        code_hash(&json!("nxc2-0001-abcd-2345")),
        Some(sha("NXC20001ABCD2345"))
    );
    // Stripping or altering the slot prefix changes the stored hash; raw code cannot bypass slot routing.
    assert_ne!(code_hash(&json!(slotted_code)), code_hash(&json!(raw_code)));
    assert_ne!(
        code_hash(&json!(slotted_code)),
        code_hash(&json!("NXC2-0002-ABCD-2345"))
    );
    assert_ne!(
        code_hash(&json!(slotted_code)),
        code_hash(&json!("NXC1-ABCD-2345"))
    );

    let raw43 = "0123456789abcdefABCDEF0123456789abcdefABCDE";
    let inner = crate::site::account::routed_for(raw43.into(), true, Some("0001")).unwrap();
    let bearer = format!("nbext_{inner}");
    let signal = format!("nbsig_{inner}");
    assert_eq!(bearer.len(), 6 + 10 + 43);
    assert_eq!(signal.len(), 6 + 10 + 43);
    assert_eq!(
        authenticate(&format!("Bearer {bearer}"), false).unwrap(),
        sha(&bearer)
    );
    assert_eq!(authenticate(&signal, true).unwrap(), sha(&signal));
    assert!(authenticate(&format!("Bearer {signal}"), false).is_err());
    assert!(authenticate(&bearer, true).is_err());
    // Changing the slot changes the credential digest.
    let other_slot = format!(
        "nbext_{}",
        crate::site::account::routed_for(raw43.into(), true, Some("0002")).unwrap()
    );
    assert_ne!(
        authenticate(&format!("Bearer {bearer}"), false).unwrap(),
        authenticate(&format!("Bearer {other_slot}"), false).unwrap()
    );

    // Forward-migrated formal account (nxf1_ / NXF1-) strictly rejects unmarked, nxc1_, and nxc2_.
    let fwd = crate::site::account::RouteMode::ForwardMigrated("a".repeat(64));
    let fwd_code = crate::site::account::pairing_for_mode(raw_code.into(), &fwd).unwrap();
    assert_eq!(fwd_code, "NXF1-ABCD-2345");
    assert_eq!(code_hash(&json!(fwd_code)), Some(sha("NXF1ABCD2345")));
    assert_ne!(code_hash(&json!(fwd_code)), code_hash(&json!(raw_code)));

    let fwd_inner = crate::site::account::routed_for_mode(raw43.into(), &fwd).unwrap();
    let fwd_bearer = format!("nbext_{fwd_inner}");
    let fwd_signal = format!("nbsig_{fwd_inner}");
    assert_eq!(
        authenticate_for_mode(&format!("Bearer {fwd_bearer}"), false, &fwd).unwrap(),
        sha(&fwd_bearer)
    );
    assert_eq!(
        authenticate_for_mode(&fwd_signal, true, &fwd).unwrap(),
        sha(&fwd_signal)
    );
    assert!(authenticate_for_mode(&format!("Bearer nbext_{raw43}"), false, &fwd).is_err());
    assert!(authenticate_for_mode(&format!("Bearer nbext_nxc1_{raw43}"), false, &fwd).is_err());
    assert!(authenticate_for_mode(&format!("Bearer {bearer}"), false, &fwd).is_err());
    assert!(authenticate_for_mode(&format!("nbsig_{raw43}"), true, &fwd).is_err());
    assert!(authenticate_for_mode(&format!("nbsig_nxc1_{raw43}"), true, &fwd).is_err());
    assert!(authenticate_for_mode(&signal, true, &fwd).is_err());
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
    assert_eq!(catalog.len(), 42);
    for item in catalog {
        let mut args = json!({"id":"i","book":"b","page":"p","chatId":"dm","botId":"b","taskId":"t","key":"k","deviceId":"d","secretId":"s","attachmentId":"a"});
        if item["name"].as_str().unwrap().starts_with("nex_group_") {
            args["groupId"] = json!("g");
        }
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

#[test]
fn work_tools_select_their_own_action_and_match_native_schemas() {
    let catalog: Value = serde_json::from_str(include_str!("tools.json")).unwrap();
    let runtime: Value = serde_json::from_str(include_str!("../runtime/catalog.json")).unwrap();
    for (suffix, extra) in [
        ("search", json!({"query":"topic"})),
        ("create", json!({"title":"topic","goal":"goal"})),
        ("attach", json!({"workId":"w"})),
        ("update", json!({"workId":"w","status":"waiting"})),
    ] {
        let name = format!("nex_group_work_{suffix}");
        let mut call = json!({"method":"tools/call","params":{"name":name,"arguments":extra}});
        assert!(mcp::request(&call).is_err());
        let mut args = extra;
        args["groupId"] = json!("g");
        args["deliveryId"] = json!("d");
        args["action"] = json!("spoof");
        call["params"]["arguments"] = args.clone();
        let mcp::Rpc::Call(request) = mcp::request(&call).unwrap() else {
            panic!("work operation");
        };
        assert_eq!(request.op, Op::GroupWork);
        assert!(!request.op.read_only());
        assert_eq!(request.object, "g");
        args["action"] = json!(suffix);
        assert_eq!(request.data, args);

        let tool = catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        let broker = runtime["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["action"] == format!("group.work.{suffix}"))
            .unwrap();
        let mut schema = broker["entry"]["parameters"].clone();
        schema["properties"]
            .as_object_mut()
            .unwrap()
            .shift_remove("action");
        assert_eq!(
            schema["required"].as_array_mut().unwrap().remove(0),
            "action"
        );
        assert_eq!(tool["inputSchema"], schema, "{name}");
    }
}

#[test]
fn board_tools_use_group_routes_and_match_broker_fields() {
    let catalog: Value = serde_json::from_str(include_str!("tools.json")).unwrap();
    let runtime: Value = serde_json::from_str(include_str!("../runtime/catalog.json")).unwrap();
    for (suffix, op) in [("read", Op::GroupBoardRead), ("write", Op::GroupBoardWrite)] {
        let name = format!("nex_group_board_{suffix}");
        let mut call = json!({"method":"tools/call","params":{"name":name,"arguments":{}}});
        assert!(mcp::request(&call).is_err());
        let args = if op == Op::GroupBoardWrite {
            json!({"groupId":"g","clientId":"c","deliveryId":"d","scope":"work","action":"update",
                "entryId":"i","expectedVersion":3,"summary":"updated","notifyBotId":"peer"})
        } else {
            json!({"groupId":"g","scope":"work","workId":"r","afterSeq":0,"includeClosed":true})
        };
        call["params"]["arguments"] = args.clone();
        let mcp::Rpc::Call(request) = mcp::request(&call).unwrap() else {
            panic!("board operation");
        };
        assert_eq!(request.op, op);
        assert_eq!(request.object, "g");
        assert_eq!(request.data, args);
        let tool = catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        let broker = runtime["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["action"] == format!("group.board.{suffix}"))
            .unwrap();
        let properties = &tool["inputSchema"]["properties"];
        let native = &broker["entry"]["parameters"];
        if op == Op::GroupBoardWrite {
            assert_eq!(properties["notifyBotId"], json!({"type":"string"}));
            assert_eq!(
                native["properties"]["notifyBotId"],
                properties["notifyBotId"]
            );
            assert_eq!(
                native["required"],
                json!(["action", "groupId", "boardAction"])
            );
            assert_eq!(
                tool["inputSchema"]["required"],
                json!(["groupId", "clientId", "action"])
            );
        } else {
            assert!(properties.get("notifyBotId").is_none());
            assert!(native["properties"].get("notifyBotId").is_none());
        }
        for (key, field) in native["properties"].as_object().unwrap() {
            if key != "action" {
                let key = if key == "boardAction" {
                    "action"
                } else {
                    key.as_str()
                };
                assert_eq!(&properties[key], field, "{name}.{key}");
            }
        }
    }
}

#[test]
fn fetch_masks_fields_counts_only_hits_and_discards_cut_prefixes() {
    use crate::domains::vault::{Masks, merge};
    let form = json!({"fields":(["a","b","c","d","e"].map(|key|json!({"key":key,"label":key,"type":"text"})))});
    let data = merge(
        &form,
        &json!({"a":"true","b":"text","c":"200","d":"status","e":"trailing-secret"}),
        None,
    )
    .expect("values");
    let mut masks = Masks::default();
    masks.include(&data);
    let res = |text: &str, truncated| Received {
        content_type: "text/plain".into(),
        status: 200,
        text: text.into(),
        truncated,
        location: None,
    };
    let v = response(
        "https://fixture.example/status",
        false,
        res("true text 200 [已隐藏] trailing-se", true),
        &masks,
        1000,
    );
    assert_eq!(
        v,
        json!({"url":"https://fixture.example/[已隐藏]","contentType":"[已隐藏]/plain","ok":true,"status":200,
       "text":"[已隐藏] [已隐藏] 200 [已隐藏] ","totalChars":"[已隐藏] [已隐藏] 200 [已隐藏] ".encode_utf16().count(),"masked":4,"truncated":true})
    );
    let mut body = " ".repeat(2 * 1024 * 1024 - 8);
    body.push_str("trailing-secret");
    let mut r = res(&body, false);
    r.content_type = "application/xhtml+xml".into();
    let v = response("https://fixture.example/", false, r, &masks, 100);
    assert_eq!(v["text"], "");
    assert_eq!(v["truncated"], true);
    let v = response(
        "https://fixture.example/",
        false,
        res("trailing-se", false),
        &masks,
        100,
    );
    assert_eq!(v["text"], "trailing-se");
}
#[test]
fn html_entities_network_numeric_hosts_and_no_body_redirect() {
    assert_eq!(
        readable(
            "<p>A &quot;&apos;&mdash;&#169;&#x2026;</p><noscript>n</noscript><svg>v</svg><iframe>x</iframe><template>t</template><p>B<br>C</p>"
        ),
        "A \"'—©…\nB\nC"
    );
    for raw in [
        "https://0x7f.1../",
        "https://0177.0.0.1../",
        "https://2130706433../",
    ] {
        assert!(address(raw, false).is_err());
        assert!(address(raw, true).is_err());
    }
    let u = address("https://a.example", false).expect("public");
    for status in [307, 308] {
        let mut v =
            json!({"method":"POST","body":null,"headers":{"Content-Type":"binary","Accept":"ok"}});
        redirect(&u, "https://b.example", false, 0, &mut v, status).expect("cross");
        assert_eq!(v["headers"], json!({"Accept":"ok"}));
    }
}
#[test]
fn save_ref_selects_edit_and_supersede_requires_identity() {
    let call = |args: Value| {
        mcp::request(
            &json!({"method":"tools/call","params":{"name":"nex_memory_save","arguments":args}}),
        )
    };
    for args in [
        json!({"id":"memory:m1"}),
        json!({"ref":"memory:m1"}),
        json!({"id":" ","ref":"m1"}),
    ] {
        let mcp::Rpc::Call(req) = call(args).expect("edit") else {
            panic!("call")
        };
        assert_eq!((req.op, req.object.as_str()), (Op::EditMemory, "m1"));
    }
    for args in [json!({"expectedVersion":1}), json!({"supersede":true})] {
        assert!(call(args).is_err());
    }
}
