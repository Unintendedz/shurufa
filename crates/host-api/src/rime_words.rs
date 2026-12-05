//! 在 librime 路径上打字时造出来的词：分段选出来、连成一段上屏的那些。
//!
//! 用途是语音的热词（`msime_client_voice_vocabulary`）。librime 的用户词典里还有所有被选过的常用词，
//! 而且从接口上分不出哪些是新词；常用词进了热词，语音会按拼音把正确的同音词改错。要手动拼出来的词才是
//! 内核不认识的词，所以只在这种时候记一笔。librime 自己一次猜对的新词分不出来，不记。
//!
//! 存在 librime 用户目录的 `made_words.json`（`{ 词: { input, count } }`），进程内只有一份，改动后立刻原子写回。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use msime_client_providers::voice::vocabulary::DictionaryEntryInput;
use serde::{Deserialize, Serialize};

const FILE: &str = "made_words.json";

/// 原有内核给新学到的用户词的权重。语音词表按权重取前若干条，造出来的词以它为底、每多打一次加一，
/// 与原词库里的用户词排在一起。
const USER_WORD_WEIGHT: i64 = 10_000;

/// 一个造出来的词。
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct MadeWord {
    /// 打它时键入的字母（不带分隔）。
    pub input: String,
    /// 这样打出来过几次。
    pub count: u64,
}

#[derive(Default)]
pub(crate) struct MadeWords {
    path: PathBuf,
    words: BTreeMap<String, MadeWord>,
}

static STORE: OnceLock<Mutex<MadeWords>> = OnceLock::new();

/// 进程里唯一的一份；第一次调用时从 `user_data` 读入，之后的路径参数不再起作用（与 librime 的用户目录一致）。
pub(crate) fn store(user_data: &Path) -> MutexGuard<'static, MadeWords> {
    STORE
        .get_or_init(|| Mutex::new(MadeWords::load(user_data.join(FILE))))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// 造出来的词，按语音词表聚合读拼音词库词条的样子给出；librime 没有启用过时为空。
///
/// 至少重复分段打出两次的稳定自造词才进入语音热词候选提示，避免偶然一次误触或临时拆词污染语音词表。
pub(crate) fn voice_entries() -> Vec<DictionaryEntryInput> {
    let Some(store) = STORE.get() else {
        return Vec::new();
    };
    let words = store.lock().unwrap_or_else(PoisonError::into_inner);
    words
        .words
        .iter()
        .filter(|(_, made)| made.count >= 2)
        .map(|(word, made)| DictionaryEntryInput {
            key: made.input.clone(),
            value: word.clone(),
            weight: USER_WORD_WEIGHT.saturating_add(i64::try_from(made.count).unwrap_or(i64::MAX)),
        })
        .collect()
}

impl MadeWords {
    /// 文件不存在或读不懂时从空开始。
    fn load(path: PathBuf) -> Self {
        let words = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, words }
    }

    #[cfg(test)]
    pub(crate) fn get(&self, word: &str) -> Option<&MadeWord> {
        self.words.get(word)
    }

    /// 记一次：`word` 是用字母 `input` 分段选出来的。
    pub(crate) fn record(&mut self, word: &str, input: &str) -> Result<(), String> {
        let made = self.words.entry(word.to_owned()).or_default();
        made.input = input.to_owned();
        made.count = made.count.saturating_add(1);
        self.save()
    }

    /// 这个词不要了（用户把它从候选里删掉了）。
    pub(crate) fn remove(&mut self, word: &str) -> Result<(), String> {
        match self.words.remove(word) {
            Some(_) => self.save(),
            None => Ok(()),
        }
    }

    /// 先写临时文件再改名，读的一方不会看到写了一半的内容。
    fn save(&self) -> Result<(), String> {
        let failed =
            |error: std::io::Error| format!("cannot save {}: {error}", self.path.display());
        let text = serde_json::to_vec_pretty(&self.words).map_err(|error| error.to_string())?;
        let staged = self.path.with_extension("json.tmp");
        std::fs::write(&staged, text).map_err(failed)?;
        std::fs::rename(&staged, &self.path).map_err(failed)
    }
}
