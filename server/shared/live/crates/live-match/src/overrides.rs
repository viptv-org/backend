use std::collections::HashMap;

use live_model::Channel;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    Guide(String),
    NoGuide,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Override {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tvg_id: Option<String>,
    pub choice: Choice,
}

#[derive(Default)]
pub struct Overrides {
    by_stream: HashMap<String, Choice>,
    by_tvg_id: HashMap<String, Choice>,
}

impl Overrides {
    pub fn new(overrides: impl IntoIterator<Item = Override>) -> Self {
        let mut all = Self::default();
        for o in overrides {
            if let Some(id) = o.stream_id {
                all.by_stream.insert(id, o.choice.clone());
            }
            if let Some(tvg) = o.tvg_id {
                all.by_tvg_id.insert(tvg.to_lowercase(), o.choice);
            }
        }
        all
    }

    pub fn choice(&self, channel: &Channel) -> Option<&Choice> {
        self.by_stream.get(&channel.id).or_else(|| {
            channel
                .tvg_id
                .as_deref()
                .and_then(|t| self.by_tvg_id.get(&t.to_lowercase()))
        })
    }
}
