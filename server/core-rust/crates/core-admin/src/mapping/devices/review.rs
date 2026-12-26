use crate::Command;
use core_domain::{
    CoreError, Result,
    domains::devices::{
        ReceiptReview, Resolution,
        review::{Channel, Endpoint, Reply, Request},
    },
    legacy_digest::hash,
};
use std::{ffi::OsString, io::Read, process::ExitCode, time::Duration};
use uuid::Uuid;
pub const COMMANDS: &[Command] = &[
    Command {
        name: "device-reviews",
        run: |args| run(args, false),
    },
    Command {
        name: "device-review-close",
        run: |args| run(args, true),
    },
];
const HELP:&str="core-admin device-reviews <wid> <cut_epoch> [after_ms after_call]
core-admin device-review-close <wid> <cut_epoch> < decision.json
stdin JSON: {\"review\":<one complete listed row>,\"resolution\":\"not_executed|stopped|closed_unknown\",\"evidence\":\"...\"}
Set CORE_DEVICE_REVIEW_ADDR (loopback) and CORE_DEVICE_REVIEW_KEY (private file).";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    review: ReceiptReview,
    resolution: Resolution,
    evidence: String,
}
fn command(args: &[OsString], close: bool, stdin: impl Read) -> Result<(Uuid, u64, Request)> {
    let get = |i: usize| {
        args.get(i)
            .and_then(|s| s.to_str())
            .ok_or(CoreError::Invalid)
    };
    let wid = get(0)?.parse::<Uuid>().map_err(|_| CoreError::Invalid)?;
    let epoch = get(1)?.parse::<u64>().map_err(|_| CoreError::Invalid)?;
    if wid.is_nil() || epoch == 0 {
        return Err(CoreError::Invalid);
    }
    let req = match (close, args.len()) {
        (true, 2) => {
            let mut bytes = zeroize::Zeroizing::new(Vec::new());
            stdin
                .take(16385)
                .read_to_end(&mut bytes)
                .map_err(|_| CoreError::Invalid)?;
            if bytes.len() > 16384 {
                return Err(CoreError::Invalid);
            }
            let decision: Decision =
                serde_json::from_slice(&bytes).map_err(|_| CoreError::Invalid)?;
            let evidence = zeroize::Zeroizing::new(decision.evidence);
            if evidence.trim().is_empty() || evidence.len() > 4096 {
                return Err(CoreError::Invalid);
            }
            Request::Close {
                review: decision.review,
                resolution: decision.resolution,
                evidence_hash: hash(&evidence),
            }
        }
        (false, 2) => Request::List { after: None },
        (false, 4) => Request::List {
            after: Some((
                get(2)?.parse().map_err(|_| CoreError::Invalid)?,
                get(3)?.to_owned(),
            )),
        },
        _ => return Err(CoreError::Invalid),
    };
    Ok((wid, epoch, req))
}
fn run(args: &[OsString], close: bool) -> ExitCode {
    if args.len() == 1 && args[0] == "--help" {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let Ok((wid, epoch, request)) = command(args, close, std::io::stdin().lock()) else {
        eprintln!("{HELP}");
        return ExitCode::FAILURE;
    };
    let Ok(Some(endpoint)) = Endpoint::configured() else {
        eprintln!("请配置本机设备核对地址和独立密钥文件");
        return ExitCode::FAILURE;
    };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return ExitCode::FAILURE;
    };
    let response = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(6), async {
            let mut socket = tokio::net::TcpStream::connect(endpoint.addr)
                .await
                .map_err(|_| CoreError::Busy)?;
            Channel {
                key: endpoint.key,
                wid,
                epoch,
            }
            .request(&mut socket, &request)
            .await
        })
        .await
    });
    match response {
        Ok(Ok(reply)) => {
            let Ok(body) = serde_json::to_string(&reply) else {
                return ExitCode::FAILURE;
            };
            println!("{body}");
            if matches!(reply, Reply::Closed | Reply::Pending { .. }) {
                return ExitCode::SUCCESS;
            }
        }
        _ => eprintln!("未取得可信回执，请用 device-reviews 重新核实状态。"),
    }
    ExitCode::FAILURE
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listed_review_and_nonempty_evidence_are_required() {
        let args = [Uuid::new_v4().to_string().into(), "1".into()];
        assert!(matches!(
            command(&args, false, &[][..]),
            Ok((_, _, Request::List { after: None }))
        ));
        let mut body = serde_json::json!({"review":{"device":"d","call":"c","argument_hash":"h","wire_hash":null,"source_cut":Uuid::new_v4(),"source_epoch":1,"recorded_at":23},"resolution":"closed_unknown","evidence":"  "});
        assert!(command(&args, true, body.to_string().as_bytes()).is_err());
        body["evidence"] = serde_json::json!("private inspection");
        let (_, _, request) = command(&args, true, body.to_string().as_bytes()).unwrap();
        assert!(
            !serde_json::to_string(&request)
                .unwrap()
                .contains("private inspection")
        );
        assert!(
            matches!(request,Request::Close{evidence_hash,..} if evidence_hash==hash("private inspection"))
        );
        for name in ["device-review-close", "device-reviews"] {
            assert_eq!(crate::commands().filter(|c| c.name == name).count(), 1);
        }
    }
}
