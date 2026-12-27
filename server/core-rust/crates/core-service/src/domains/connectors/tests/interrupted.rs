//! Exercise the production sender and the database with a local OAuth
//! peer that consumes the request before losing all or part of the reply.
use super::*;
use core_domain::{access::EffectKey, domains::external_bots::sha};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::oneshot,
};

#[derive(Debug, Clone, Copy)]
enum Fault {
    NoHeaders,
    ShortBody,
    Oversize,
    ChunkedOversize,
    InvalidJson,
}

async fn serve(listener: TcpListener, fault: Fault, mut stop: oneshot::Receiver<()>) -> usize {
    let mut requests = 0;
    loop {
        let (socket, _) = tokio::select! {
            _ = &mut stop => return requests,
            next = listener.accept() => next.expect("accept"),
        };
        let mut io = BufReader::new(socket);
        let mut line = String::new();
        io.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("POST "));
        let mut length = None;
        loop {
            line.clear();
            assert_ne!(io.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let size = length.expect("size");
        assert!((1..4096).contains(&size));
        io.read_exact(&mut vec![0; size]).await.expect("full POST");
        requests += 1;
        let header = match fault {
            Fault::NoHeaders => continue,
            Fault::ShortBody => "Content-Length: 64\r\n\r\n{",
            Fault::Oversize => "Content-Length: 32001\r\n\r\n",
            Fault::ChunkedOversize => "Transfer-Encoding: chunked\r\n\r\n7d01\r\n",
            Fault::InvalidJson => "Content-Length: 1\r\n\r\n{",
        };
        io.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\n{header}").as_bytes())
            .await
            .unwrap();
        if matches!(fault, Fault::ChunkedOversize) {
            io.write_all(&vec![b' '; 32001]).await.unwrap();
            let _ = io.write_all(b"\r\n0\r\n\r\n").await;
        }
    }
}

#[tokio::test]
async fn lost_oauth_responses_preserve_credentials_and_are_not_replayed() {
    async fn scenario(db: Database) {
        let owner = Principal::User("local-owner".into());
        let ctx = context(db.wid, owner.clone()).await;
        let worker = context(db.wid, Principal::Job(WORK.into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let cases = [
            Fault::NoHeaders,
            Fault::ShortBody,
            Fault::Oversize,
            Fault::ChunkedOversize,
            Fault::InvalidJson,
        ];
        for (index, fault) in cases.into_iter().enumerate() {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!(
                "http://localhost:{}/",
                listener.local_addr().unwrap().port()
            )
            .parse()
            .unwrap();
            let (stop, stopped) = oneshot::channel();
            let server = tokio::spawn(serve(listener, fault, stopped));
            let key = VaultKey::from_root(&[5; 32], None).unwrap();
            let old = json!({"accessToken":"fixture","refreshToken":"rotating","expiresAt":0});
            let encrypted = key.encrypt_json(&old).unwrap();
            let stamp = sha(&encrypted);
            let material=key.encrypt_json(&json!({"credential":old, "code":"once", "redirect":"local","verifier":"fixture","deviceCode":"poll"})).unwrap();
            // Only fixture strings and synthetic ciphertext enter this isolated source.
            let mut seed = String::new();
            for (op, provider) in [
                ("exchange", "gmail"),
                ("refresh", "github"),
                ("device_poll", "github"),
                ("revoke", "gmail"),
            ] {
                let id = format!("case{index}-{op}");
                let key = EffectKey::new(WORK, &id, &id, 0).unwrap();
                let effect = key.as_str();
                let ticket = sha(effect);
                seed.push_str(&format!("INSERT INTO app.personal_connectors(wid,id,provider,name,url,transport,credential,created_at)
                    VALUES(app.current_wid(),'{id}','{provider}','test','https://example.invalid','http','{encrypted}',1);
                    INSERT INTO app.connector_work(wid,id,operation,provider,target,version,stamp,request_hash,material,created_at,session_id,session_version)
                    VALUES(app.current_wid(),'{ticket}','{op}','{provider}','{id}',1,'{stamp}','fixture','{material}',floor(extract(epoch FROM clock_timestamp())*1000),'owner',1);
                    INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at)
                    VALUES(app.current_wid(),'{effect}','connectors.work','{ticket}','ready',clock_timestamp());"));
                if matches!(op, "exchange" | "device_poll") {
                    seed.push_str(&format!("INSERT INTO app.connector_oauth(wid,id,session_id,session_version,provider,redirect,target,target_version,expires_at,status)
                      VALUES(app.current_wid(),'{id}','owner',1,'{provider}','local','{id}',1,9007199254740991,'exchanging');"));
                }
            }
            db.seed(&store, &ctx, &fence, &seed).await;
            let state = AppState::new(
                CancellationToken::new(),
                HttpConfig {
                    core_id: "test".into(),
                    now: std::time::SystemTime::now,
                },
                store.clone(),
                Arc::new(Owner(db.wid, owner.clone())),
            )
            .with_service(key)
            .with_service(Connectors {
                port: Box::new(Mock::default()),
                transport: Box::new(transport::tests::Loopback(url)),
                config: Config {
                    github: Some(Client {
                        id: "test".into(),
                        secret: "fixture".into(),
                        redirect: None,
                    }),
                    ..config()
                },
            });
            for n in [1, 0, 1] {
                (JOBS[n].run)(jobs::Run {
                    state: state.clone(),
                    context: worker.clone(),
                    fence: fence.clone(),
                    stop: CancellationToken::new(),
                    phase: jobs::Phase::Tick,
                })
                .await
                .expect("dispatch and recover");
            }
            stop.send(()).expect("peer");
            assert_eq!(server.await.unwrap(), 4, "{fault:?}");
            let retained: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.connector_work w
                JOIN app.outbox o ON o.wid=w.wid AND o.payload_ref=w.id
                JOIN app.personal_connectors c ON c.wid=w.wid AND c.id=w.target
                WHERE w.wid=$1 AND w.target LIKE $2 AND c.credential=$3 AND c.version=1
                AND o.kind='connectors.work' AND o.state='unknown' AND o.attempts=1
                AND w.result->>'unknown'='true' AND w.material IS NULL
                AND (w.operation<>'refresh' OR (c.error=$4 AND c.scan_retry_at IS NULL))",
            )
            .bind(db.wid)
            .bind(format!("case{index}-%"))
            .bind(&encrypted)
            .bind(GH_REFRESH_UNKNOWN)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(retained, 4, "{fault:?}");
        }
    }
    isolated(scenario).await;
}
