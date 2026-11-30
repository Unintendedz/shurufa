//! librime 路径上的固定排位与置顶：某段拼音下，把指定的候选固定在第 1–5 位（置顶就是第 1 位）。
//!
//! 这是用户明确给出的位置，不是排序：librime 的候选顺序与学习不受它影响，会话层只在显示时把固定的候选放到
//! 指定的格子上。数据存在 librime 用户目录的 `fixed_positions.json` 里（`{ 拼音: { 位置: 候选 } }`），
//! 进程内只有一份，改动后立刻原子写回。同一段拼音的同一个位置只留一条，同一个候选只占一个位置。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// 可以固定的位置数。
pub(crate) const SLOTS: u8 = 5;

const FILE: &str = "fixed_positions.json";

/// 一段拼音下各位置上固定的候选文本。
pub(crate) type Slots = BTreeMap<u8, String>;

#[derive(Default)]
pub(crate) struct FixedPositions {
    path: PathBuf,
    entries: BTreeMap<String, Slots>,
}

static STORE: OnceLock<Mutex<FixedPositions>> = OnceLock::new();

/// 进程里唯一的一份；第一次调用时从 `user_data` 读入，之后的路径参数不再起作用（与 librime 的用户目录一致）。
pub(crate) fn store(user_data: &Path) -> MutexGuard<'static, FixedPositions> {
    STORE
        .get_or_init(|| Mutex::new(FixedPositions::load(user_data.join(FILE))))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl FixedPositions {
    /// 文件不存在或读不懂时从空开始。
    fn load(path: PathBuf) -> Self {
        let entries = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, entries }
    }

    /// `input` 这段拼音下固定的候选；没有时为 `None`。
    pub(crate) fn slots(&self, input: &str) -> Option<&Slots> {
        self.entries.get(input).filter(|slots| !slots.is_empty())
    }

    /// 把 `text` 固定到 `input` 下的第 `position` 位；它原来占的位置让出来，这个位置原来的候选被顶掉。
    pub(crate) fn fix(&mut self, input: &str, text: &str, position: u8) -> Result<(), String> {
        if !(1..=SLOTS).contains(&position) || input.is_empty() || text.is_empty() {
            return Err("invalid candidate position".to_owned());
        }
        let slots = self.entries.entry(input.to_owned()).or_default();
        slots.retain(|_, fixed| fixed != text);
        slots.insert(position, text.to_owned());
        self.save()
    }

    /// 取消 `text` 在 `input` 下的固定；返回原来有没有。
    pub(crate) fn clear(&mut self, input: &str, text: &str) -> Result<bool, String> {
        let Some(slots) = self.entries.get_mut(input) else {
            return Ok(false);
        };
        let before = slots.len();
        slots.retain(|_, fixed| fixed != text);
        let removed = slots.len() != before;
        if slots.is_empty() {
            self.entries.remove(input);
        }
        if removed {
            self.save()?;
        }
        Ok(removed)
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
