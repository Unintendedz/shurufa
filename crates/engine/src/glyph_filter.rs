//! Tab 字形筛选的匹配规则，给组字不在本 crate 里的会话用（`msime-host-api` 的 librime 路径）。
//!
//! 规则与本 crate 会话里的筛选（`session::stroke_filter`）是同一份：码只含笔画键 `h` `s` `p` `n` `z`、
//! `d`（点，同 `n`）和 `x`（任意一笔）且至少有一笔具体笔画时，按 `msime-stroke.db` 的笔顺前缀比；
//! 任何码都另按部件比（`local::chaizi`）。两种方式有一种合上就算合码。

use std::collections::HashSet;
use std::path::Path;

use crate::local::chaizi;
use crate::session::stroke_filter::{stroke_keys, StrokeDictionary};

/// 只读打开的笔画词库。
pub struct GlyphDictionary {
    strokes: StrokeDictionary,
}

impl GlyphDictionary {
    /// 只读打开 `msime-stroke.db`；文件缺失或版本不对时报错。
    pub fn open(path: &Path) -> Result<Self, String> {
        StrokeDictionary::open_read_only(path)
            .map(|strokes| Self { strokes })
            .map_err(|error| error.to_string())
    }

    /// 筛选码 `code` 的匹配器。
    pub fn matcher(&self, code: &str) -> Result<GlyphMatcher, String> {
        let strokes = match stroke_keys(code).filter(|keys| !keys.is_empty()) {
            Some(keys) => Some(
                self.strokes
                    .characters_with_stroke_prefix(&keys)
                    .map_err(|error| error.to_string())?,
            ),
            None => None,
        };
        Ok(GlyphMatcher {
            code: code.to_owned(),
            strokes,
        })
    }
}

/// 一串筛选码对应的匹配器。
pub struct GlyphMatcher {
    code: String,
    /// 码能当笔顺读时，笔顺以它开头的字。
    strokes: Option<HashSet<char>>,
}

impl GlyphMatcher {
    /// `character` 合不合码。
    pub fn matches(&self, character: char) -> bool {
        self.strokes
            .as_ref()
            .is_some_and(|strokes| strokes.contains(&character))
            || chaizi::matches_component_filter(character, &self.code)
    }
}
