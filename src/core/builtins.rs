use crate::core::model::MirrorNode;

pub fn default_nodes() -> Vec<MirrorNode> {
    serde_json::from_str(include_str!("../../mirrors.json")).expect("invalid bundled mirrors.json")
}
