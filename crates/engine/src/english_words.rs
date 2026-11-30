//! 中文组字里的英文单词补全规则，给组字不在本 crate 里的会话用（`msime-host-api` 的 librime 路径）。
//!
//! 词典、取哪些词、哪一条领先，与本 crate 会话里的混排（`ime::queries` 的 `mixed`）是同一份规则：
//!
//! - 输入不少于 `minimum_prefix` 个字母时给前缀补全；
//! - 3 个字母起、不足 `minimum_prefix`、且拆不成完整拼音音节的输入也给补全（`short_prefix_completion`），
//!   首页只放「正好拼出输入的那个词 + 2 条」；
//! - 其余 2 个字母以上的输入只给正好拼出它的那个词；
//! - 输入不少于 `minimum_prefix` 个字母、拆不成完整拼音音节，并且第一条正好拼出它时，这一条领先（占首位）。
//!
//! 「拆不成完整拼音音节」按音节表判定（`pinyin::segment::is_complete_pinyin_input`）。

use std::path::Path;

use crate::assets;
use crate::dictionary::english::EnglishDictionary;
use crate::ime::queries::MIXED_ENGLISH_LIMIT;
use crate::pinyin::segment::is_complete_pinyin_input;
use crate::types::EnglishInputOptions;

/// 只读打开的英文词典。
pub struct EnglishWords {
    dictionary: EnglishDictionary,
}

/// 一段输入对应的英文行。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EnglishRows {
    /// 词典给出的词（显示拼写），按它的顺序；与已有候选重复的由调用方去掉。
    pub words: Vec<String>,
    /// 其中至多这么多条放进首页。
    pub first_page: usize,
    /// 第一条正好拼出输入、而输入拆不成完整音节：去重后它还在的话占首位；否则各条依次放在首选之后。
    pub leads: bool,
}

impl EnglishWords {
    /// 打开资源目录里的英文词典；打不开时为 `None`。
    pub fn open(resources: &Path) -> Option<Self> {
        let dictionary =
            EnglishDictionary::open(&resources.join(assets::ENGLISH_DICTIONARY), None, None);
        dictionary.ready().then_some(Self { dictionary })
    }

    /// 整段组字 `input` 对应的英文行；不是纯小写字母、或不足两个字母时没有。
    pub fn rows(&self, input: &str, options: EnglishInputOptions) -> EnglishRows {
        if !options.mixed_candidates
            || input.len() < 2
            || !input.bytes().all(|byte| byte.is_ascii_lowercase())
        {
            return EnglishRows::default();
        }
        let long = input.len() >= options.minimum_prefix;
        let whole_syllables = is_complete_pinyin_input(input);
        let short = options.short_prefix_completion
            && (3..options.minimum_prefix).contains(&input.len())
            && !whole_syllables;
        let rows = if long || short {
            self.dictionary.query_prefix(input, MIXED_ENGLISH_LIMIT)
        } else {
            self.dictionary.query_exact(input).into_iter().collect()
        };
        let exact = rows.first().is_some_and(|row| row.pinyin.as_str() == input);
        EnglishRows {
            first_page: if short {
                (usize::from(exact) + 2).min(options.first_page_count)
            } else {
                options.first_page_count
            },
            leads: long && !whole_syllables && exact,
            words: rows.into_iter().map(|row| row.word.into_string()).collect(),
        }
    }
}
