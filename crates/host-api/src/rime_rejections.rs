//! librime 路径上被用户改掉的语境首选：某段拼音下，语境首选把一条候选换到了第一位，用户却明确选了别的候选。
//!
//! 这是用户明确给出的否定。记下之后，这段拼音下语境首选不再把这条候选提到第一位；librime 自己的排序与学习
//! 不受影响，它凭词频排到第一位时照常显示。数据存在 librime 用户目录的 `context_rejections.json` 里
//! （`{ 拼音: [候选] }`），进程内只有一份，改动后立刻原子写回。删掉其中一条或整个文件就是撤销。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

const FILE: &str = "context_rejections.json";

#[derive(Default)]
pub(crate) struct Rejections {
    path: PathBuf,
    entries: BTreeMap<String, BTreeSet<String>>,
}

static STORE: OnceLock<Mutex<Rejections>> = OnceLock::new();

/// 进程里唯一的一份；第一次调用时从 `user_data` 读入，之后的路径参数不再起作用（与 librime 的用户目录一致）。
pub(crate) fn store(user_data: &Path) -> MutexGuard<'static, Rejections> {
    STORE
        .get_or_init(|| Mutex::new(Rejections::load(user_data.join(FILE))))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Rejections {
    /// 文件不存在或读不懂时从空开始。
    fn load(path: PathBuf) -> Self {
        let entries = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, entries }
    }

    /// `input` 这段拼音下，`text` 有没有被用户改掉过。
    pub(crate) fn contains(&self, input: &str, text: &str) -> bool {
        self.entries
            .get(input)
            .is_some_and(|texts| texts.contains(text))
    }

    /// 记下 `text` 在 `input` 下被改掉了；已经记过时不动文件。
    pub(crate) fn add(&mut self, input: &str, text: &str) -> Result<(), String> {
        if input.is_empty() || text.is_empty() {
            return Ok(());
        }
        let added = self
            .entries
            .entry(input.to_owned())
            .or_default()
            .insert(text.to_owned());
        if added {
            self.save()?;
        }
        Ok(())
    }

    /// 先写临时文件再改名，读的一方不会看到写了一半的内容。
    fn save(&self) -> Result<(), String> {
        let failed =
            |error: std::io::Error| format!("cannot save {}: {error}", self.path.display());
        let text = serde_json::to_vec_pretty(&self.entries).map_err(|error| error.to_string())?;
        let staged = self.path.with_extension("json.tmp");
        std::fs::write(&staged, text).map_err(failed)?;
        std::fs::rename(&staged, &self.path).map_err(failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rejected_candidate_is_remembered_per_input_and_survives_a_reload() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(FILE);
        let mut rejections = Rejections::load(path.clone());
        assert!(!rejections.contains("heshi", "合适"));
        rejections.add("heshi", "合适").unwrap();
        rejections.add("heshi", "合适").unwrap();
        rejections.add("", "合适").unwrap();
        assert!(rejections.contains("heshi", "合适"));
        assert!(!rejections.contains("heshi", "何时"));
        assert!(!rejections.contains("he'shi", "合适"));
        let reloaded = Rejections::load(path.clone());
        assert!(reloaded.contains("heshi", "合适"));
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "{\n  \"heshi\": [\n    \"合适\"\n  ]\n}"
        );
    }
}
