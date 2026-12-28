//! Public health includes only approved launcher paths and processes
//! registered by the same W instance. No environment, input or work paths.
use super::{Inspect, challenge};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Chat,
    Maintenance,
    Pdf,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Child {
    pub pid: u32,
    pub kind: Kind,
    pub argv: Vec<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Children {
    pub workspace_pid: u32,
    #[serde(deserialize_with = "entries")]
    pub children: Vec<Child>,
}

fn named<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("named health evidence")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Object(std::marker::PhantomData))
}
fn entries<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Child>, D::Error> {
    #[derive(Deserialize)]
    struct Item(#[serde(deserialize_with = "named")] Child);
    Ok(Vec::<Item>::deserialize(d)?
        .into_iter()
        .map(|v| v.0)
        .collect())
}
pub(super) fn present<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Children>, D::Error> {
    let proof: Children = named(d)?;
    if !proof.matches(proof.workspace_pid, None) {
        return Err(serde::de::Error::custom("invalid workspace child evidence"));
    }
    Ok(Some(proof))
}
impl Children {
    pub fn matches(&self, workspace: u32, expected_base: Option<&str>) -> bool {
        if workspace <= 1
            || workspace > i32::MAX as u32
            || self.workspace_pid != workspace
            || !(1..=4).contains(&self.children.len())
        {
            return false;
        }
        let mut seen = BTreeSet::new();
        let mut counts = [0usize; 3];
        let mut base = expected_base;
        for c in &self.children {
            if c.pid <= 1 || c.pid > i32::MAX as u32 || c.pid == workspace || !seen.insert(c.pid) {
                return false;
            }
            let Some(current) = c
                .argv
                .first()
                .and_then(|p| p.strip_suffix("/node/bin/node"))
            else {
                return false;
            };
            if !matches!(
                current,
                "/Users/Shared/nexbot-local" | "/Users/Shared/nexbot-drill"
            ) || base.is_some_and(|v| current != v)
            {
                return false;
            }
            base = Some(current);
            let index = match c.kind {
                Kind::Chat => 0,
                Kind::Maintenance => 1,
                Kind::Pdf => 2,
            };
            counts[index] += 1;
            if counts[index] > [2, 1, 1][index] {
                return false;
            }
            let runner = format!("{current}/current/server/core-rust/pi-runner/");
            if c.kind == Kind::Pdf {
                if c.argv.len() != 3
                    || c.argv[1] != "--max-old-space-size=256"
                    || c.argv[2] != format!("{runner}pdf.mjs")
                {
                    return false;
                }
            } else if c.argv.len() != 2 || c.argv[1] != format!("{runner}index.ts") {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Round {
    pub boot: Uuid,
    pub request_id: Uuid,
    #[serde(
        default,
        deserialize_with = "challenge",
        skip_serializing_if = "Option::is_none"
    )]
    pub sample_id: Option<Uuid>,
}
impl From<&Inspect> for Round {
    fn from(q: &Inspect) -> Self {
        Self {
            boot: q.boot,
            request_id: q.request_id,
            sample_id: q.root_observation.sample_id,
        }
    }
}
pub(super) fn round<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Round, D::Error> {
    let r: Round = named(d)?;
    if r.boot.is_nil()
        || r.request_id.is_nil()
        || r.sample_id
            .is_some_and(|id| id.is_nil() || id == r.request_id)
    {
        return Err(serde::de::Error::custom("invalid workspace round"));
    }
    Ok(r)
}
pub(super) fn requested<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Round>, D::Error> {
    round(d).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default, deserialize_with = "super::present")]
        workspace_children: Option<Children>,
    }
    #[test]
    fn controller_shape_requires_named_unique_pids_exact_images_and_class_limits() {
        let base = "/Users/Shared/nexbot-local";
        let node = format!("{base}/node/bin/node");
        let entry = |id: u32, kind: &str| json!({"pid":id,"kind":kind,"argv":[node,format!("{base}/current/server/core-rust/pi-runner/index.ts")]});
        let pdf = json!({"pid":54,"kind":"pdf","argv":[node,"--max-old-space-size=256",format!("{base}/current/server/core-rust/pi-runner/pdf.mjs")]});
        let shape = |rows: serde_json::Value| json!({"workspace_children":{"workspace_pid":30,"children":rows}});
        let ok = shape(json!([
            entry(51, "chat"),
            entry(52, "chat"),
            entry(53, "maintenance"),
            pdf
        ]));
        let valid = serde_json::from_value::<Reply>(ok.clone())
            .unwrap()
            .workspace_children
            .unwrap();
        assert!(valid.matches(30, Some(base)));
        assert!(!valid.matches(35, None));
        assert!(!valid.matches(30, Some("/Users/Shared/nexbot-drill")));
        assert!(
            serde_json::from_str::<Reply>("{}")
                .unwrap()
                .workspace_children
                .is_none()
        );
        for bad in [
            json!({"workspace_children":null}),
            json!({"workspace_children":[30,[entry(40,"chat")]]}),
            shape(json!([])),
            shape(json!([[50, "chat", []]])),
            shape(json!([entry(30, "chat")])),
            shape(json!([entry(41, "chat"), entry(41, "chat")])),
            shape(json!([entry(41, "maintenance"), entry(42, "maintenance")])),
            shape(json!([
                entry(41, "chat"),
                entry(42, "chat"),
                entry(43, "chat")
            ])),
            shape(json!([entry(41, "pdf")])),
            shape(json!([entry(41, "other")])),
        ] {
            assert!(serde_json::from_value::<Reply>(bad).is_err())
        }
        for bad in [
            ok.to_string()
                .replace("\"pid\":51", "\"pid\":51,\"p\\u0069d\":51"),
            ok.to_string()
                .replace("\"pid\":51", "\"pid\":51,\"env\":{}"),
            ok.to_string().replace("256", "512"),
            ok.to_string().replace("index.ts", "other.ts"),
        ] {
            assert!(serde_json::from_str::<Reply>(&bad).is_err());
        }
    }
}
