//! Room ticket: `lumora1` + base32(postcard(topic, host address)).

use iroh::EndpointAddr;
use iroh_gossip::TopicId;
use serde::{Deserialize, Serialize};

const PREFIX: &str = "lumora1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ticket {
    pub topic: TopicId,
    pub host: EndpointAddr,
}

impl Ticket {
    pub fn encode(&self) -> String {
        let bytes = postcard::to_allocvec(self).expect("ticket serialization is infallible");
        let mut s = data_encoding::BASE32_NOPAD.encode(&bytes);
        s.make_ascii_lowercase();
        format!("{PREFIX}{s}")
    }

    pub fn decode(s: &str) -> Option<Self> {
        let s = s.trim();
        let body = s.strip_prefix(PREFIX)?;
        let bytes = data_encoding::BASE32_NOPAD
            .decode(body.to_ascii_uppercase().as_bytes())
            .ok()?;
        postcard::from_bytes(&bytes).ok()
    }
}
