use super::*;
#[test]
fn exact_restricted_routes() {
    let wrong = json!({"id":"other","botId":"other"});
    for op in ["topics", "messages", "tasks", "context"] {
        let path = format!("/api/agents/{op}");
        assert!(allowed("GET", &path, "bot=b", &wrong, "b").is_ok());
        for q in ["", "botId=b", "bot=other", "bot=b&bot=other"] {
            assert!(allowed("GET", &path, q, &wrong, "b").is_err(), "{path} {q}")
        }
        assert!(allowed("POST", &path, "bot=b", &wrong, "b").is_err());
    }
    for path in [
        "agents/input",
        "agents/read",
        "agents/cancel",
        "agents/retry",
        "agents/edit",
        "agents/delete-topic",
        "bots/model",
    ] {
        let route = format!("/api/{path}");
        let key = if path == "bots/model" { "id" } else { "botId" };
        assert!(allowed("POST", &route, "", &json!({(key):"b"}), "b").is_ok());
        assert!(allowed("POST", &route, "bot=b", &wrong, "b").is_err());
        assert!(allowed("POST", &route, "", &Value::Null, "b").is_err());
        assert!(allowed("GET", &route, "bot=b", &wrong, "b").is_err())
    }
    for (method, paths) in [
        (
            "GET",
            &[
                "agents/finance",
                "agents/skills",
                "finance/models",
                "finance/alias",
                "finance/aliases",
                "finance/alias/context",
            ][..],
        ),
        (
            "POST",
            &[
                "finance/alias",
                "finance/alias/compact",
                "finance/alias/delete",
            ][..],
        ),
    ] {
        for path in paths {
            let route = format!("/api/{path}");
            assert!(allowed(method, &route, "", &wrong, "b").is_ok());
            assert!(allowed(method, &route, "", &wrong, "").is_err());
            assert!(allowed(method, &format!("{route}/"), "", &wrong, "b").is_err());
            for bad in ["OPTIONS", "HEAD", "DELETE", "PUT", "PATCH"] {
                assert!(allowed(bad, &route, "", &wrong, "b").is_err())
            }
        }
    }
    for path in [
        "devices/phone",
        "finance/channel",
        "finance/exchange",
        "state",
        "events",
        "agents/search",
        "agents/messages/delete",
        "connectors/grant",
        "wecom",
        "client/logout",
        "bots/lifecycle/preview",
        "agents/../finance/aliases",
        "finance/%61lias",
        "secrets",
        "todos",
        "",
    ] {
        for method in ["GET", "POST"] {
            assert!(
                allowed(
                    method,
                    &format!("/api/{path}"),
                    "bot=b",
                    &json!({"botId":"b","id":"b"}),
                    "b"
                )
                .is_err(),
                "{method} {path}"
            )
        }
    }
}
#[test]
fn cursors_and_audience() {
    let mut v = json!({"cursorVersion":2,"nextCursor":5,"hasMore":true,"messages":[{"id":42,"cursor":5,"sessionId":"s","role":"user","content":"x","createdAt":1}]});
    assert!(HistoryPage::parse(&v, 4, 2).is_ok());
    assert!(HistoryPage::parse(&v, 5, 2).is_err());
    v["cursorVersion"] = json!(1);
    assert!(HistoryPage::parse(&v, 4, 2).is_err());
    let reports = json!({"nextCursor":4,"events":[{"cursor":4,"instanceId":"i","reportId":"id","kind":"daily","version":"1","views":[{"audience":"private","verified":true,"content":"x"}]}]});
    assert!(Feed::Public.page(&reports, "i", 3).is_err());
    assert!(Feed::Private.page(&reports, "j", 3).is_err());
    assert!(Feed::Private.page(&reports, "i", 4).is_err());
    assert_eq!(Feed::Private.page(&reports, "i", 3).unwrap().1.len(), 1);
}
#[tokio::test]
async fn local_upstream() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stock = Stock::new(
        &format!("http://{}", socket.local_addr().unwrap()),
        "x".repeat(32),
        "i".into(),
        "c".into(),
        None,
    )
    .unwrap();
    assert!(stock.authenticate("Bearer bad").is_err());
    stock
        .authenticate(&format!("Bearer {}", "x".repeat(32)))
        .unwrap();
    let task = tokio::spawn(async move {
        let (mut conn, _) = socket.accept().await.unwrap();
        let mut buf = [0; 4096];
        let len = conn.read(&mut buf).await.unwrap();
        let req = std::str::from_utf8(&buf[..len]).unwrap();
        assert!(req.contains("POST /api/v1/finance/delegations/verify "));
        assert!(req.contains("x-finance-delegation: lease"));
        let body=json!({"instanceId":"i","coreId":"c","subject":"u","issuer":"issuer","expiresAt":now()+60000,"delegationId":"g"}).to_string();
        conn.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    });
    let v = stock
        .request(
            "delegations/verify",
            Some(json!({})),
            Auth::Delegation("lease"),
            None,
        )
        .await
        .unwrap();
    stock.check(&v, "issuer", None).unwrap();
    for field in ["instanceId", "coreId", "expiresAt"] {
        let mut bad = v.clone();
        bad[field] = Value::Null;
        assert!(matches!(
            stock.check(&bad, "issuer", None),
            Err(CoreError::Identity { status: 502, .. })
        ));
    }
    assert!(stock.check(&v, "other", None).is_err());
    task.await.unwrap()
}
