//! Assertions run through both standalone listeners and the isolated old
//! server. Never include credentials, response bodies or account data in logs.
use super::*;

async fn request(
    client: &Client,
    origin: &str,
    token: &str,
    method: &str,
    path: &str,
    input: &Value,
) -> (u16, Value) {
    let mut req = client
        .request(method.parse().unwrap(), format!("{origin}{path}"))
        .bearer_auth(token);
    if method != "GET" {
        req = req.json(input);
    }
    let response = req.send().await.unwrap();
    let status = response.status().as_u16();
    let body = response
        .json()
        .await
        .unwrap_or_else(|_| panic!("expected JSON at {method} {path}"));
    (status, body)
}

impl Pair<'_> {
    async fn fields(
        &mut self,
        tokens: (&str, &str),
        method: &str,
        path: &str,
        input: Value,
        expected: u16,
        fields: &[&str],
    ) {
        let ((old, a), (new, b)) = tokio::join!(
            request(&self.client, self.legacy, tokens.0, method, path, &input),
            request(&self.client, self.rust, tokens.1, method, path, &input)
        );
        eprintln!("DOMAIN {method} {path} {old} {new}");
        if (old, new) != (expected, expected) {
            self.failures.push(format!("{method} {path} status"));
        }
        for field in fields {
            if a.pointer(field).is_none() || a.pointer(field) != b.pointer(field) {
                self.failures.push(format!("{method} {path} {field}"));
            }
        }
    }

    pub(super) async fn domains(
        &mut self,
        user: (&str, &str),
        db: &Database,
        wid: Uuid,
        session: &str,
    ) {
        self.fields(
            user,
            "GET",
            "/api/cli-agents/auto-approval",
            Value::Null,
            200,
            &[
                "/enabled",
                "/selection",
                "/script",
                "/version",
                "/available",
                "/defaultScript",
            ],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/cli-agents/auto-approval/history",
            Value::Null,
            200,
            &[""],
        )
        .await;
        self.fields(user, "GET", "/api/todos", Value::Null, 200, &["/items"])
            .await;
        for action in ["disable", "enable"] {
            self.fields(
                user,
                "POST",
                "/api/todos/daily-panel",
                json!({"action":action}),
                200,
                &[""],
            )
            .await;
        }
        self.fields(
            user,
            "GET",
            "/api/secrets",
            Value::Null,
            200,
            &["/items", "/deleted"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/secrets/fixture",
            Value::Null,
            400,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/secrets/sec_aaaaaaaaaaaa",
            Value::Null,
            404,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/secrets/sec_aaaaaaaaaaaa/reveal-ticket",
            json!({}),
            404,
            &["/error"],
        )
        .await;
        for path in [
            "/api/routines/occurrence?id=missing",
            "/api/routines/occurrence?id=",
        ] {
            self.fields(user, "GET", path, Value::Null, 400, &["/error"])
                .await;
        }
        self.fields(
            user,
            "GET",
            "/api/routines/occurrence?id=o",
            Value::Null,
            200,
            &[
                "/occurrence/id",
                "/occurrence/status",
                "/occurrence/name",
                "/attempts",
                "/task",
                "/messages",
                "/steps",
                "/streaming",
            ],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/jobs/history?botId=fixture",
            Value::Null,
            200,
            &["/jobs", "/nextOffset"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/jobs/detail?id=missing",
            Value::Null,
            400,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/jobs/history",
            Value::Null,
            400,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/connector-monitors/list",
            json!({}),
            200,
            &["/monitors"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/connectors/oauth/status?id=missing",
            Value::Null,
            400,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/connectors/oauth/cancel",
            json!({"id":"missing"}),
            400,
            &["/error"],
        )
        .await;
        let toggle = json!({"id":"local-mcp","version":1,"enabled":false});
        self.fields(
            user,
            "POST",
            "/api/connectors/toggle",
            toggle.clone(),
            200,
            &["/ok"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/connectors/toggle",
            toggle,
            400,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/groups/list",
            json!({}),
            200,
            &[
                "/groups/0/id",
                "/groups/0/name",
                "/groups/0/rules",
                "/groups/0/unread",
                "/manualOnly",
            ],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/groups/defaults",
            json!({}),
            200,
            &["/version", "/rules"],
        )
        .await;
        for path in ["/api/groups/get", "/api/groups/history"] {
            self.fields(
                user,
                "POST",
                path,
                json!({"groupId":"missing"}),
                404,
                &["/error"],
            )
            .await;
        }
        // Board routes exist only in Rust. Exercise both signed templates on
        // the isolated room seeded by Peer, including the post-commit view.
        let (write_status, post) = request(
            &self.client,
            self.rust,
            user.1,
            "POST",
            "/api/groups/board/write",
            &json!({"groupId":"room","clientId":"fixture-post","action":"post",
                "kind":"finding","summary":"fixture","authorId":"team"}),
        )
        .await;
        assert_eq!(write_status, 200);
        assert_eq!(post["entry"]["authorId"], "owner");
        let (read_status, board) = request(
            &self.client,
            self.rust,
            user.1,
            "POST",
            "/api/groups/board/list",
            &json!({"groupId":"room"}),
        )
        .await;
        assert_eq!(read_status, 200);
        assert_eq!(board["boardSeq"], post["boardSeq"]);
        assert_eq!(board["entries"][0], post["entry"]);
        assert!(board["works"].is_array());
        self.fields(
            user,
            "POST",
            "/api/cli-agents/hide",
            json!({}),
            400,
            &["/code"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/cli-agents/seen",
            json!({"all":true}),
            200,
            &["/ok"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/cli-agents/seen",
            json!({}),
            400,
            &["/code"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/cli-agents",
            Value::Null,
            200,
            &[
                "/sessions",
                "/workbench",
                "/deletedKeys",
                "/requests",
                "/queues",
                "/paused",
            ],
        )
        .await;
        self.speech(user).await;
        self.devices(user, db, wid).await;
        for path in ["/api/node", "/api/node/reconcile"] {
            self.fields(user, "POST", path, json!({}), 403, &["/error"])
                .await;
        }
        let view = &[
            "/apps/0/id",
            "/apps/0/name",
            "/apps/0/enabled",
            "/apps/0/connection",
            "/apps/0/version",
            "/apps/0/ownerBound",
        ];
        self.fields(user, "GET", "/api/wecom", Value::Null, 200, view)
            .await;
        let change = json!({"id":"local-wecom","version":1,"enabled":false});
        self.fields(
            user,
            "POST",
            "/api/wecom/toggle",
            change.clone(),
            200,
            &["/ok"],
        )
        .await;
        self.fields(user, "POST", "/api/wecom/toggle", change, 400, &["/error"])
            .await;
        self.fields(user, "GET", "/api/wecom", Value::Null, 200, view)
            .await;
        for path in [
            "/api/agents/finance",
            "/api/finance/models",
            "/api/finance/aliases",
        ] {
            let (status, _) =
                request(&self.client, self.rust, user.1, "GET", path, &Value::Null).await;
            assert_eq!(status, 404, "{path}");
        }
        for path in ["/api/client/push/register", "/api/client/push/unregister"] {
            self.fields(user, "POST", path, json!({}), 200, &["/enabled"])
                .await;
        }
        let browser = |origin: &str, token: &str| {
            self.client
                .post(format!("{origin}/api/client/push/register"))
                .header("cookie", format!("nex={token}"))
                .header("native-bearer", "true")
                .header("x-nex-native-bearer", "1")
                .json(&json!({}))
                .send()
        };
        let (a, b) = tokio::join!(browser(self.legacy, user.0), browser(self.rust, user.1));
        let (a, b) = (a.unwrap(), b.unwrap());
        eprintln!(
            "DOMAIN POST /api/client/push/register {} {}",
            a.status().as_u16(),
            b.status().as_u16()
        );
        assert_eq!((a.status().as_u16(), b.status().as_u16()), (403, 403));
        assert_eq!(
            a.json::<Value>().await.unwrap()["error"],
            b.json::<Value>().await.unwrap()["error"]
        );

        let cross = |origin: &str, token: &str| {
            self.client
                .post(format!("{origin}/api/client/push/register"))
                .bearer_auth(token)
                .header("sec-fetch-site", "cross-site")
                .json(&json!({}))
                .send()
        };
        let (a, b) = tokio::join!(cross(self.legacy, user.0), cross(self.rust, user.1));
        let (a, b) = (a.unwrap(), b.unwrap());
        eprintln!(
            "DOMAIN POST /api/client/push/register {} {}",
            a.status().as_u16(),
            b.status().as_u16()
        );
        assert_eq!((a.status().as_u16(), b.status().as_u16()), (403, 403));
        assert_eq!(
            a.json::<Value>().await.unwrap()["error"],
            b.json::<Value>().await.unwrap()["error"]
        );

        self.fields(
            user,
            "GET",
            "/api/attachments/notfound",
            Value::Null,
            400,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/attachments",
            json!({"botId":"team","name":"empty.txt","data":""}),
            400,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/attachments/archive",
            json!({"botId":"team","uploadId":Uuid::new_v4(),"cancel":true}),
            200,
            &["/cancelled"],
        )
        .await;
        self.bots(user, db, wid).await;
        self.models(user).await;
        self.cli(user).await;
        self.teams(user, db, wid).await;
        let defaults = "/api/cli-agents/dispatch-defaults";
        let fields = &["/global/primary", "/global/fallback", "/bots"];
        self.fields(user, "GET", defaults, Value::Null, 200, fields)
            .await;
        self.fields(user,"PUT",defaults,json!({"global":{"primary":{"deviceId":null,"engine":"codex","model":"fixture","effort":""}}}),200,fields).await;
        self.fields(user, "GET", defaults, Value::Null, 200, fields)
            .await;
        self.fields(user, "PUT", defaults, json!({"global":null}), 200, fields)
            .await;
        let profile = &["/nickname", "/isCustom", "/quota/used", "/quota/limit"];
        self.fields(
            user,
            "POST",
            "/api/user/nickname",
            json!({"nickname":"Compose"}),
            200,
            profile,
        )
        .await;
        self.fields(user, "GET", "/api/user/profile", Value::Null, 200, profile)
            .await;
        self.fields(
            user,
            "POST",
            "/api/user/avatar",
            json!({"appearance":{"kind":"preset","id":"cap"},"version":0}),
            200,
            &["/appearance", "/version", "/animated"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/user/avatar",
            json!({"appearance":{"kind":"preset","id":"beat"},"version":0}),
            400,
            &["/error"],
        )
        .await;
        self.fields(user, "POST", "/api/client/logout", json!({}), 200, &["/ok"])
            .await;
        assert_eq!(
            status(
                &self.client,
                self.rust,
                "GET",
                "/api/user/profile",
                Some(user.1)
            )
            .await
            .0,
            401
        );
        timeout(Duration::from_secs(15),async {
            loop {
                let revoked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.user_sessions WHERE wid=$1 AND id=$2 AND revoked_at IS NOT NULL)")
                    .bind(wid).bind(session).fetch_one(&db.admin).await.unwrap();
                if revoked { break; }
                sleep(Duration::from_millis(100)).await;
            }
        }).await.expect("logout must reach the W session projection");
    }
}

impl Pair<'_> {
    async fn bots(&mut self, user: (&str, &str), db: &Database, wid: Uuid) {
        self.fields(
            user,
            "GET",
            "/api/agents/skills",
            Value::Null,
            200,
            &["/skills"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/bots/avatars/notfound",
            Value::Null,
            404,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/bots/lifecycle/operations/notfound",
            Value::Null,
            404,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/bots/avatars",
            json!({"data":"!"}),
            400,
            &["/error"],
        )
        .await;

        // The bot, inbox and audit record must commit together.
        let input = json!({"name":"Compose bot","instructions":"Offline"});
        let ((old, a), (new, b)) = tokio::join!(
            request(
                &self.client,
                self.legacy,
                user.0,
                "POST",
                "/api/bots",
                &input
            ),
            request(&self.client, self.rust, user.1, "POST", "/api/bots", &input)
        );
        eprintln!("DOMAIN POST /api/bots {old} {new}");
        assert_eq!((old, new), (200, 200));
        assert!(a["id"].is_string() && b["id"].is_string());
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.bots b JOIN app.inbox i ON (i.wid,i.bot_id)=(b.wid,b.id) WHERE b.wid=$1 AND b.name='Compose bot'")
                .bind(wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(count, 1);
    }
}

impl Pair<'_> {
    async fn models(&mut self, user: (&str, &str)) {
        self.fields(
            user,
            "POST",
            "/api/models/limits",
            json!({"provider":"openai","endpoint":"https://example.invalid/v1","model":"demo"}),
            200,
            &[
                "/contextWindow",
                "/maxOutputTokens",
                "/automatic/contextBudget",
                "/status",
            ],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/models/list",
            json!({"connectionId":"compose"}),
            400,
            &["/error"],
        )
        .await;
        let selection = json!({"connectionId":"compose","version":0,"models":["demo","demo"]});
        self.fields(
            user,
            "POST",
            "/api/models/images",
            selection.clone(),
            200,
            &["/version", "/models"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/models/images",
            selection,
            400,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "POST",
            "/api/image-models/save",
            json!({}),
            410,
            &["/error"],
        )
        .await;
    }
}

impl Pair<'_> {
    async fn cli(&mut self, user: (&str, &str)) {
        for (method, input) in [
            ("GET", Value::Null),
            ("PUT", json!({"paused":true})),
            ("GET", Value::Null),
            ("PUT", json!({"paused":false})),
        ] {
            self.fields(
                user,
                method,
                "/api/cli-agents/pause",
                input,
                200,
                &["/paused"],
            )
            .await;
        }
        self.fields(
            user,
            "GET",
            "/api/cli-agents/requests",
            Value::Null,
            200,
            &["/requests"],
        )
        .await;
        self.fields(
            user,
            "PUT",
            "/api/cli-agents/supervision",
            json!({"settings":{"transientRetry":false}}),
            200,
            &["/global/transientRetry"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/cli-agents/accounts?deviceId=fixture",
            Value::Null,
            200,
            &["/accounts", "/api", "/shell"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/cli-agents/accounts",
            Value::Null,
            400,
            &["/error"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/cli-agents/worktrees",
            Value::Null,
            200,
            &["/worktrees"],
        )
        .await;
        self.fields(
            user,
            "GET",
            "/api/cli-agents/worktrees?repoRoot=/offline",
            Value::Null,
            400,
            &["/error"],
        )
        .await;
        let input = json!({"deviceId":"fixture","repoRoot":"/offline","path":"/offline/tree","name":"offline"});
        let ((old, a), (new, b)) = tokio::join!(
            request(
                &self.client,
                self.legacy,
                user.0,
                "POST",
                "/api/cli-agents/worktrees",
                &input
            ),
            request(
                &self.client,
                self.rust,
                user.1,
                "POST",
                "/api/cli-agents/worktrees",
                &input
            )
        );
        eprintln!("DOMAIN POST /api/cli-agents/worktrees {old} {new}");
        assert_eq!((old, new), (200, 200));
        assert_eq!(a["worktree"]["name"], "offline");
        assert_eq!(b["worktree"]["name"], a["worktree"]["name"]);
    }
}

impl Pair<'_> {
    async fn teams(&mut self, user: (&str, &str), db: &Database, wid: Uuid) {
        for (path, input, result) in [
            (
                "/api/bots/dispatches/accept",
                json!({"id":"approve"}),
                "/accepted",
            ),
            (
                "/api/bots/dispatches/cancel",
                json!({"key":"dev:pi:cancel"}),
                "/cancelled",
            ),
        ] {
            self.fields(
                user,
                "POST",
                path,
                input.clone(),
                200,
                &["/ok", result, "/id", "/key"],
            )
            .await;
            self.fields(user, "POST", path, input, 200, &["/ok", result])
                .await;
        }
        let result: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM app.bot_cli_dispatches WHERE wid=$1 ORDER BY id",
        )
        .bind(wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(result, ["completed", "cancelled"]);
    }
}

impl Pair<'_> {
    async fn devices(&mut self, user: (&str, &str), db: &Database, wid: Uuid) {
        let path = "/api/devices";
        let body = json!({"name":"Offline device","platform":"linux"});
        let ((old, a), (new, b)) = tokio::join!(
            request(&self.client, self.legacy, user.0, "POST", path, &body),
            request(&self.client, self.rust, user.1, "POST", path, &body)
        );
        eprintln!("DOMAIN POST {path} {old} {new}");
        assert_eq!((old, new), (200, 200));
        for result in [&a, &b] {
            for field in ["deviceId", "token"] {
                assert!(result[field].as_str().is_some_and(|s| !s.is_empty()));
            }
        }
        let id = b["deviceId"].as_str().unwrap();
        for (op, fields) in [
            ("binding", &["status", "tokenMatchesActive"][..]),
            ("rename", &["ok", "name"]),
            ("revoke", &["ok", "revoked"]),
            ("binding", &["status", "tokenMatchesActive"]),
        ] {
            let path = format!("/api/devices/{op}");
            let input = |v: &Value| match op {
                "rename" => json!({"deviceId":v["deviceId"],"name":"Renamed"}),
                "revoke" => json!({"id":v["deviceId"]}),
                _ => json!({"id":v["deviceId"],"deviceToken":v["token"]}),
            };
            let (left, right) = (input(&a), input(&b));
            let ((old, x), (new, y)) = tokio::join!(
                request(&self.client, self.legacy, user.0, "POST", &path, &left),
                request(&self.client, self.rust, user.1, "POST", &path, &right)
            );
            eprintln!("DOMAIN POST {path} {old} {new}");
            assert_eq!((old, new), (200, 200), "{path}");
            for field in fields {
                assert!(
                    x.get(field).is_some() && x.get(field) == y.get(field),
                    "{op}/{field}"
                );
            }
            if op == "revoke" {
                assert_eq!(y["revoked"], true);
            }
        }
        timeout(Duration::from_secs(15),async {
            loop {
                let removed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.directory_head WHERE target_wid=$1 AND kind='device' AND object_id=$2 AND digest IS NULL)")
                    .bind(wid).bind(id).fetch_one(&db.admin).await.unwrap();
                if removed {break}
                sleep(Duration::from_millis(100)).await;
            }
        }).await.expect("G must receive revocation from W");
    }
}

impl Pair<'_> {
    async fn speech(&mut self, user: (&str, &str)) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::{
            connect_async,
            tungstenite::{Message, client::IntoClientRequest},
        };
        async fn run(origin: &str, token: &str, cmd: &Value) -> (u16, Value) {
            let url = format!(
                "{}/api/dictation/stream",
                origin.replace("http://", "ws://")
            );
            let mut req = url.into_client_request().unwrap();
            req.headers_mut()
                .insert("authorization", format!("Bearer {token}").parse().unwrap());
            let (mut ws, resp) = connect_async(req).await.unwrap();
            ws.send(Message::Text(cmd.to_string().into()))
                .await
                .unwrap();
            let msg = ws.next().await.unwrap().unwrap();
            (
                resp.status().as_u16(),
                serde_json::from_str(msg.to_text().unwrap()).unwrap(),
            )
        }
        for (cmd, code) in [
            (json!({"type":"start","version":1}), "unavailable"),
            (json!({"type":"start","version":2}), "invalid"),
            (json!({"type":"unknown"}), "invalid"),
        ] {
            let ((old, a), (new, b)) = timeout(Duration::from_secs(10), async {
                tokio::join!(run(self.legacy, user.0, &cmd), run(self.rust, user.1, &cmd))
            })
            .await
            .unwrap();
            eprintln!("DOMAIN GET /api/dictation/stream {old} {new}");
            assert_eq!((old, new), (101, 101));
            assert_eq!(a, b);
            assert_eq!(b, json!({"type":"error","code":code}));
        }
    }
}
