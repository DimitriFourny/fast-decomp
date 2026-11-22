//! Temporary experiment switches (environment variables), read once.

use std::sync::OnceLock;

pub(crate) fn knob(name: &'static str) -> Option<&'static str> {
    static KNOBS: OnceLock<Vec<(&'static str, String)>> = OnceLock::new();
    let knobs = KNOBS.get_or_init(|| {
        let names = [
            "FD_GREEDY", "FD_FOCUS", "FD_TRIAL", "FD_MERGE", "FD_CROSS", "FD_SPLIT", "FD_UNTHREAD", "FD_MERGE_ALL",
            "FD_SPLIT_EFFECTS", "FD_SPLIT_MAX", "FD_CROSS_DEBUG", "FD_CONSTDIFF", "FD_SPLIT_LOG", "FD_TRIALS", "FD_SINGLE", "FD_ROUNDS",
        ];
        names.iter().filter_map(|&n| std::env::var(n).ok().map(|v| (n, v))).collect()
    });
    knobs.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_str())
}
