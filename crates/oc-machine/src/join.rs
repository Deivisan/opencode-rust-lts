//! Join strings (2.4.5 `machine/join.ts`): `ocjoin_` and the base64url of plain JSON the worker parses too. ocd
//! prints URL reach only: the iroh entry is never added (iroh is not ported), though one in a decoded string is kept.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

const PREFIX: &str = "ocjoin_";
/// Longer than any join string this home prints, so a hostile one is refused before it is decoded.
pub const MAX_LENGTH: usize = 4_096;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// A way a join string tells the worker to reach this server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InviteReach {
    Url(String),
    Iroh,
}

impl InviteReach {
    pub fn to_json(&self) -> Value {
        match self {
            InviteReach::Url(url) => json!({ "type": "url", "url": url }),
            InviteReach::Iroh => json!({ "type": "iroh" }),
        }
    }

    pub fn from_json(value: &Value) -> Option<InviteReach> {
        match value.get("type")?.as_str()? {
            "url" => Some(InviteReach::Url(value.get("url")?.as_str()?.to_string())),
            "iroh" => Some(InviteReach::Iroh),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join {
    pub home: [u8; 32],
    pub secret: [u8; 32],
    pub expires: i64,
    pub reach: Vec<InviteReach>,
}

pub fn encode(value: &Join) -> String {
    let wire = json!({
        "v": 1,
        "home": URL_SAFE_NO_PAD.encode(value.home),
        "secret": URL_SAFE_NO_PAD.encode(value.secret),
        "expires": value.expires,
        "reach": value.reach.iter().map(InviteReach::to_json).collect::<Vec<_>>(),
    });
    format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(wire.to_string()))
}

/// Encoded length of a join string carrying `reach` and `expires`.
pub fn encoded_length(reach: &[InviteReach], expires: i64) -> usize {
    encode(&Join { home: [0; 32], secret: [0; 32], expires, reach: reach.to_vec() }).len()
}

fn key(value: Option<&Value>) -> Option<[u8; 32]> {
    let bytes = URL_SAFE_NO_PAD.decode(value?.as_str()?).ok()?;
    bytes.try_into().ok()
}

pub fn decode(text: &str) -> Option<Join> {
    if text.len() > MAX_LENGTH {
        return None;
    }
    let encoded = text.strip_prefix(PREFIX)?;
    // Only canonical text passes, as the strict decoder the worker uses.
    let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
    if URL_SAFE_NO_PAD.encode(&bytes) != encoded {
        return None;
    }
    let wire: Value = serde_json::from_slice(&bytes).ok()?;
    if wire.get("v")?.as_f64()? != 1.0 {
        return None;
    }
    let expires = wire.get("expires")?;
    let expires = expires.as_i64().filter(|e| (0..=MAX_SAFE_INTEGER).contains(e)).or_else(|| {
        expires.as_f64().filter(|f| f.fract() == 0.0 && *f >= 0.0 && *f <= MAX_SAFE_INTEGER as f64).map(|f| f as i64)
    })?;
    let reach = wire.get("reach")?.as_array()?;
    if !reach.iter().all(Value::is_object) {
        return None;
    }
    Some(Join {
        home: key(wire.get("home"))?,
        secret: key(wire.get("secret"))?,
        expires,
        reach: reach.iter().filter_map(InviteReach::from_json).collect(),
    })
}
