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
