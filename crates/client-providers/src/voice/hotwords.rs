//! Hotwords from the user's dictionary for on-device recognition.
//!
//! Models with native hotword support take the list as recognizer input. For the ones without (the catalog marks them `"hotwords": "pinyin"`), `correct` applies the same list to the final transcript: a run of Chinese characters that sounds like a hotword but is written differently is replaced by the hotword, which is how a name the model has never seen still comes out the way the user spells it.

use pinyin::ToPinyinMulti;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

/// 从万象基础词库提取的现代汉语高频常用词表（权重 >= 8000 的 2–4 字纯汉字词形，按 UTF-8 字节序升序）。
const COMMON_WORDS_DATA: &str = include_str!("common_words.txt");

fn common_words() -> &'static [&'static str] {
    static WORDS: OnceLock<Vec<&'static str>> = OnceLock::new();
    WORDS
        .get_or_init(|| {
            COMMON_WORDS_DATA
                .lines()
                .filter(|line| !line.is_empty())
                .collect()
        })
        .as_slice()
}

/// 判断给定词形是否属于现代汉语高频常用词，用于拦截同音或模糊音热词的盲目覆盖。
pub(crate) fn is_common_word(word: &str) -> bool {
    common_words().binary_search(&word).is_ok()
}

/// How many hotwords a session carries by default. Recognizers slow down with long lists, and a user dictionary can hold thousands of words.
pub const DEFAULT_HOTWORD_LIMIT: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotword {
    pub text: String,
    /// Toneless, lowercase syllables separated by single spaces, one per character (`ü` written `v`).
    pub pinyin: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DictionaryHotwordPage {
    pub entries: Vec<(String, String, i64)>,
    pub has_more: bool,
}

/// Read bounded dictionary pages and turn their weighted entries into hotwords.
pub fn hotwords_from_dictionary_pages<E>(
    limit: usize,
    page_size: usize,
    max_rows: usize,
    mut read_page: impl FnMut(usize, usize) -> Result<Option<DictionaryHotwordPage>, E>,
) -> Result<Vec<Hotword>, E> {
    let mut rows: Vec<(String, String, i64)> = Vec::with_capacity(max_rows);
    let mut offset = 0;
    while limit > 0 && offset < max_rows {
        let Some(page) = read_page(offset, page_size)? else {
            break;
        };
        let count = page.entries.len();
        rows.extend(page.entries);
        offset += count;
        if count == 0 || !page.has_more {
            break;
        }
    }
    rows.sort_by_key(|(_, _, weight)| std::cmp::Reverse(*weight));
    Ok(hotwords_from_entries(
        rows.iter()
            .map(|(text, pinyin, _)| (text.as_str(), pinyin.as_str())),
        limit,
    ))
}

/// Build the hotword list from `(text, stored pinyin)` dictionary entries, in the order given.
///
/// Only words of at least two characters, all of them Chinese, are kept: a single character matches far too much of any transcript, and other scripts have no pinyin to compare. The stored pinyin (`ni'hao`, `ni hao`, `ni3hao3`) is normalized; when it does not give one syllable per character it is derived from the text instead. Repeated texts are kept once, and at most `limit` words are returned.
pub fn hotwords_from_entries<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a str)>,
    limit: usize,
) -> Vec<Hotword> {
    let mut seen = HashSet::new();
    let mut hotwords = Vec::new();
    for (text, stored) in entries {
        if hotwords.len() >= limit {
            break;
        }
        let text = text.trim();
        let characters: Vec<char> = text.chars().collect();
        if characters.len() < 2 || !characters.iter().all(|&ch| is_han(ch)) {
            continue;
        }
        let syllables = match normalized_syllables(stored) {
            Some(syllables) if syllables.len() == characters.len() => syllables,
            _ => match aligned_readings(stored, &characters).or_else(|| {
                characters
                    .iter()
                    .map(|&ch| readings(ch).into_iter().next())
                    .collect()
            }) {
                Some(syllables) => syllables,
                None => continue,
            },
        };
        if seen.is_empty() {
            seen.reserve(limit);
            hotwords.reserve(limit);
        }
        if seen.insert(text.to_owned()) {
            hotwords.push(Hotword {
                text: text.to_owned(),
                pinyin: syllables.join(" "),
            });
        }
    }
    hotwords
}

struct PreparedHotword {
    order: usize,
    characters: Vec<char>,
    syllables: Vec<String>,
    fuzzy_keys: Vec<String>,
    tones: Vec<Option<u8>>,
}

/// 按拼音替换汉字热词，合并 zh/z、ch/c、sh/s、n/l 及 an/ang、en/eng、in/ing 模糊读音。
///
/// 同长度多条竞争热词按「已有精确词形优先 -> 声调匹配字数最多 -> 精确无模糊音节数最多 -> 词表顺序」择优，
/// 并继续保留常用词与跨常用双字词边界保护。
pub fn correct(text: &str, hotwords: &[Hotword]) -> String {
    let mut prepared: Vec<PreparedHotword> = Vec::with_capacity(hotwords.len());
    prepared.extend(hotwords.iter().enumerate().filter_map(|(order, hotword)| {
        let characters: Vec<char> = hotword.text.chars().collect();
        let syllables = normalized_syllables(&hotword.pinyin)?;
        (characters.len() >= 2
            && syllables.len() == characters.len()
            && characters.iter().all(|&ch| is_han(ch)))
        .then(|| {
            let fuzzy_keys = syllables.iter().map(|syllable| fuzzy(syllable)).collect();
            let tones = word_primary_tones(&characters, &syllables);
            PreparedHotword {
                order,
                characters,
                syllables,
                fuzzy_keys,
                tones,
            }
        })
    }));
    if prepared.is_empty() {
        return text.to_owned();
    }
    // 同长度保持原词表顺序，长词优先分组匹配。
    prepared.sort_by(|a, b| {
        b.characters
            .len()
            .cmp(&a.characters.len())
            .then_with(|| a.order.cmp(&b.order))
    });

    let characters: Vec<char> = text.chars().collect();
    struct CharPhonetics {
        fuzzy_keys: Vec<String>,
        toned: Vec<(String, Option<u8>)>,
    }
    let phonetics: Vec<Option<CharPhonetics>> = characters
        .iter()
        .map(|&ch| {
            is_han(ch).then(|| {
                let toned = toned_readings(ch);
                let mut fuzzy_keys = Vec::with_capacity(toned.len());
                for (plain, _) in &toned {
                    let key = fuzzy(plain);
                    if !fuzzy_keys.contains(&key) {
                        fuzzy_keys.push(key);
                    }
                }
                CharPhonetics { fuzzy_keys, toned }
            })
        })
        .collect();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    'outer: while index < characters.len() {
        if phonetics[index].is_some() {
            let mut group_start = 0;
            while group_start < prepared.len() {
                let len = prepared[group_start].characters.len();
                let mut group_end = group_start + 1;
                while group_end < prepared.len() && prepared[group_end].characters.len() == len {
                    group_end += 1;
                }
                let group = &prepared[group_start..group_end];
                group_start = group_end;

                let end = index + len;
                if end > characters.len() {
                    continue;
                }

                let mut matched_candidates: Vec<&PreparedHotword> = Vec::new();
                for cand in group {
                    let matches = (0..len).all(|offset| {
                        phonetics[index + offset]
                            .as_ref()
                            .is_some_and(|item| item.fuzzy_keys.contains(&cand.fuzzy_keys[offset]))
                    });
                    if matches {
                        matched_candidates.push(cand);
                    }
                }
                if matched_candidates.is_empty() {
                    continue;
                }

                // 同长度已有精确词形直接放行，不被其他同音词覆盖。
                if let Some(exact) = group
                    .iter()
                    .find(|cand| cand.characters.as_slice() == &characters[index..end])
                {
                    output.extend(exact.characters.iter());
                    index = end;
                    continue 'outer;
                }

                // 常用词直接保护：若原文窗口本身是现代汉语高频常用词，禁止用同音或模糊音热词覆盖。
                let span: String = characters[index..end].iter().collect();
                if is_common_word(&span) {
                    continue;
                }
                // 双音节跨词边界保护：若窗口跨在左右两个高频常用双字词的边界上，禁止腰斩相邻常用词。
                if len == 2 && index > 0 && index + 2 < characters.len() {
                    let left_pair: String = characters[index - 1..index + 1].iter().collect();
                    let right_pair: String = characters[index + 1..index + 3].iter().collect();
                    if is_common_word(&left_pair) && is_common_word(&right_pair) {
                        continue;
                    }
                }

                // 在声调、精确无模糊音节与词表顺序上择优挑选唯一热词。
                let Some(best) = matched_candidates.into_iter().max_by_key(|cand| {
                    let mut tone_matches = 0usize;
                    let mut exact_syllables = 0usize;
                    for offset in 0..len {
                        let Some(item) = phonetics[index + offset].as_ref() else {
                            continue;
                        };
                        if item
                            .toned
                            .iter()
                            .any(|(plain, _)| plain == &cand.syllables[offset])
                        {
                            exact_syllables += 1;
                        }
                        if let Some(target_tone) = cand.tones[offset] {
                            let tone_hit = item.toned.iter().any(|(plain, tone)| {
                                *tone == Some(target_tone)
                                    && fuzzy(plain) == cand.fuzzy_keys[offset]
                            });
                            if tone_hit {
                                tone_matches += 1;
                            }
                        }
                    }
                    (tone_matches, exact_syllables, std::cmp::Reverse(cand.order))
                }) else {
                    continue;
                };

                // 消耗整个窗口，避免较短热词再次改写其中一部分。
                output.extend(best.characters.iter());
                index = end;
                continue 'outer;
            }
        }
        output.push(characters[index]);
        index += 1;
    }
    output
}

/// CJK unified ideographs, including the extension blocks and compatibility ideographs.
fn is_han(ch: char) -> bool {
    matches!(ch as u32,
        0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0x20000..=0x2A6DF
        | 0x2A700..=0x2EBEF
        | 0x30000..=0x3134F)
}

/// 存下来的拼音是一整串没有分隔的字母时，把它按字切开：每个字取它的一个读音，连起来正好是这串字母。
/// 切不出来（读音表里没有键入的那个读音）时为 `None`。
fn aligned_readings(stored: &str, characters: &[char]) -> Option<Vec<String>> {
    fn fit(letters: &str, characters: &[char], syllables: &mut Vec<String>) -> bool {
        let Some((first, rest)) = characters.split_first() else {
            return letters.is_empty();
        };
        for reading in readings(*first) {
            if let Some(remaining) = letters.strip_prefix(reading.as_str()) {
                syllables.push(reading);
                if fit(remaining, rest, syllables) {
                    return true;
                }
                syllables.pop();
            }
        }
        false
    }
    if stored.is_empty() || !stored.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return None;
    }
    let mut syllables = Vec::with_capacity(characters.len());
    fit(stored, characters, &mut syllables).then_some(syllables)
}

/// 提取单字的全部带数字声调拼音 `(无声调规范音节, 声调 1..=5)`，按常见读音排序去重。
pub(crate) fn toned_readings(ch: char) -> Vec<(String, Option<u8>)> {
    let Some(multi) = ch.to_pinyin_multi() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(multi.count());
    for reading in multi {
        let plain = normalize_syllable(reading.plain());
        if plain.is_empty() {
            continue;
        }
        let raw = reading.with_tone_num_end();
        let tone = raw
            .as_bytes()
            .last()
            .and_then(|&b| matches!(b, b'1'..=b'5').then_some(b - b'0'));
        let pair = (plain, tone);
        if !out.contains(&pair) {
            out.push(pair);
        }
    }
    out
}

/// 提取多音节热词对应各字的优先声调：按音节匹配每个汉字最贴合的声调，回退首个读音声调。
pub(crate) fn word_primary_tones(
    characters: &[char],
    plain_syllables: &[String],
) -> Vec<Option<u8>> {
    characters
        .iter()
        .zip(plain_syllables.iter())
        .map(|(&ch, syllable)| {
            let toned = toned_readings(ch);
            toned
                .iter()
                .find(|(plain, _)| plain == syllable)
                .and_then(|(_, tone)| *tone)
                .or_else(|| toned.first().and_then(|(_, tone)| *tone))
        })
        .collect()
}

/// 暴露供同模块复用（含模糊声调与声母折叠）。
pub(crate) fn fuzzy_syllable_key(syllable: &str) -> String {
    fuzzy(syllable)
}

/// Every toneless reading of one character, most common first.
fn readings(ch: char) -> Vec<String> {
    let mut readings = Vec::new();
    for (plain, _) in toned_readings(ch) {
        if !readings.contains(&plain) {
            readings.push(plain);
        }
    }
    readings
}

/// `Lü3` -> `lv`: lowercase, tone digits and marks dropped, `ü` written `v`.
fn normalize_syllable(syllable: &str) -> String {
    let mut out = String::with_capacity(syllable.len());
    for ch in syllable.chars().flat_map(char::to_lowercase) {
        match ch {
            'a'..='z' => out.push(ch),
            'ü' => out.push('v'),
            'ā' | 'á' | 'ǎ' | 'à' => out.push('a'),
            'ē' | 'é' | 'ě' | 'è' => out.push('e'),
            'ī' | 'í' | 'ǐ' | 'ì' => out.push('i'),
            'ō' | 'ó' | 'ǒ' | 'ò' => out.push('o'),
            'ū' | 'ú' | 'ǔ' | 'ù' => out.push('u'),
            'ǖ' | 'ǘ' | 'ǚ' | 'ǜ' => out.push('v'),
            _ => {}
        }
    }
    out
}

/// Split stored pinyin into normalized syllables on apostrophes, whitespace, hyphens and tone digits. `None` if anything is left that is not a syllable.
fn normalized_syllables(pinyin: &str) -> Option<Vec<String>> {
    let token_capacity = pinyin
        .chars()
        .filter(|ch| *ch == '\'' || *ch == '-' || ch.is_whitespace() || ch.is_ascii_digit())
        .count()
        .saturating_add(1);
    let mut syllables = Vec::with_capacity(token_capacity);
    let mut current = String::new();
    let mut chars = pinyin.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' || ch == '-' || ch.is_whitespace() || ch.is_ascii_digit() {
            if !current.is_empty() {
                syllables.push(normalize_syllable(&current));
                current.clear();
            }
        } else if ch == 'u' && chars.peek() == Some(&':') {
            chars.next();
            current.push('ü');
        } else if ch.is_alphabetic() {
            current.push(ch);
        } else {
            return None;
        }
    }
    if !current.is_empty() {
        syllables.push(normalize_syllable(&current));
    }
    (!syllables.is_empty() && syllables.iter().all(|syllable| !syllable.is_empty()))
        .then_some(syllables)
}

/// The comparison key for one syllable with the fuzzy pairs folded together.
fn fuzzy(syllable: &str) -> String {
    let (initial, rest) = if let Some(rest) = syllable.strip_prefix("zh") {
        ("z", rest)
    } else if let Some(rest) = syllable.strip_prefix("ch") {
        ("c", rest)
    } else if let Some(rest) = syllable.strip_prefix("sh") {
        ("s", rest)
    } else if let Some(rest) = syllable
        .strip_prefix('n')
        .filter(|rest| !rest.is_empty() && *rest != "g")
    {
        ("l", rest)
    } else {
        ("", syllable)
    };
    let rest = if let Some(stem) = rest.strip_suffix("ang") {
        format!("{stem}an")
    } else if let Some(stem) = rest.strip_suffix("eng") {
        format!("{stem}en")
    } else if let Some(stem) = rest.strip_suffix("ing") {
        format!("{stem}in")
    } else {
        rest.to_owned()
    };
    format!("{initial}{rest}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hotword(text: &str, pinyin: &str) -> Hotword {
        Hotword {
            text: text.into(),
            pinyin: pinyin.into(),
        }
    }

    #[test]
    fn a_homophone_is_replaced_by_the_hotword() {
        let hotwords = [hotword("明天科技", "ming tian ke ji")];
        assert_eq!(correct("我在名天科技上班", &hotwords), "我在明天科技上班");
    }

    #[test]
    fn fuzzy_initials_and_finals_match() {
        // zh/z, sh/s, n/l, in/ing, en/eng, an/ang.
        let hotwords = [
            hotword("张三", "zhang san"),
            hotword("牛郎", "niu lang"),
            hotword("心声", "xin sheng"),
        ];
        assert_eq!(correct("找赞散来了", &hotwords), "找张三来了");
        assert_eq!(correct("刘郎织女", &hotwords), "牛郎织女");
        assert_eq!(correct("星神", &hotwords), "心声");
    }

    #[test]
    fn longest_hotword_wins_and_replacements_do_not_overlap() {
        let hotwords = [
            hotword("天科", "tian ke"),
            hotword("明天科技", "ming tian ke ji"),
        ];
        assert_eq!(correct("名天科技", &hotwords), "明天科技");
        // Already written as the longer hotword: the shorter one must not rewrite part of it.
        let hotwords = [
            hotword("田可", "tian ke"),
            hotword("明天科技", "ming tian ke ji"),
        ];
        assert_eq!(correct("明天科技和天科", &hotwords), "明天科技和田可");
    }

    #[test]
    fn an_exact_hotword_survives_an_earlier_homophone() {
        let hotwords = [hotword("明天", "ming tian"), hotword("名天", "ming tian")];
        assert_eq!(correct("名天和明天", &hotwords), "名天和明天");
        assert_eq!(correct("铭天", &hotwords), "明天");
        let reversed = [hotwords[1].clone(), hotwords[0].clone()];
        assert_eq!(correct("名天和明天", &reversed), "名天和明天");
        assert_eq!(correct("铭天", &reversed), "名天");
    }

    #[test]
    fn a_longer_match_still_wins_over_a_shorter_exact_hotword() {
        let hotwords = [
            hotword("名天", "ming tian"),
            hotword("明天科技", "ming tian ke ji"),
        ];
        assert_eq!(correct("名天科技", &hotwords), "明天科技");
    }

    #[test]
    fn an_exact_hotword_survives_an_earlier_fuzzy_match() {
        let hotwords = [hotword("张三", "zhang san"), hotword("赞散", "zan san")];
        assert_eq!(correct("赞散和张三", &hotwords), "赞散和张三");
    }

    #[test]
    fn non_chinese_text_and_single_characters_are_left_alone() {
        let hotwords = [hotword("张", "zhang"), hotword("张三", "zhang san")];
        assert_eq!(correct("章 hello 三", &hotwords), "章 hello 三");
        assert_eq!(correct("", &hotwords), "");
        assert_eq!(correct("章", &hotwords), "章");
        assert_eq!(correct("彰散。", &hotwords), "张三。");
    }

    #[test]
    fn a_polyphonic_character_matches_any_of_its_readings() {
        // 长 reads chang and zhang.
        let hotwords = [hotword("张江", "zhang jiang")];
        assert_eq!(correct("长江", &hotwords), "张江");
    }

    #[test]
    fn entries_are_normalized_filtered_deduplicated_and_capped() {
        let entries = [
            ("明天科技", "ming'tian'ke'ji"),
            ("张三", "Zhang3 San1"),
            ("张三", "zhang'san"),
            ("女儿", "nü'er"),
            ("绿色", "lu:'se"),
            ("我", "wo"),
            ("GitHub", "github"),
            ("A股", "a'gu"),
            // Stored pinyin that does not fit the word is derived from the text instead.
            ("北京", "beijing"),
        ];
        let hotwords = hotwords_from_entries(entries.iter().map(|(t, p)| (*t, *p)), 200);
        assert_eq!(
            hotwords,
            vec![
                hotword("明天科技", "ming tian ke ji"),
                hotword("张三", "zhang san"),
                hotword("女儿", "nv er"),
                hotword("绿色", "lv se"),
                hotword("北京", "bei jing"),
            ]
        );
        let capped = hotwords_from_entries(entries.iter().map(|(t, p)| (*t, *p)), 2);
        assert_eq!(capped.len(), 2);
    }

    #[test]
    fn invalid_entries_do_not_reserve_hotword_capacity() {
        let entries = [("我", "wo"), ("GitHub", "github"), ("A股", "a'gu")];
        let hotwords =
            hotwords_from_entries(entries.iter().map(|(text, pinyin)| (*text, *pinyin)), 200);
        assert!(hotwords.is_empty());
        assert_eq!(hotwords.capacity(), 0);
    }

    #[test]
    fn unseparated_letters_are_cut_by_the_readings_of_each_character() {
        // 「行」的第一个读音是 xing；键入的是 hang，按键入的切。
        let cut = hotwords_from_entries([("银行", "yinhang"), ("重庆", "chongqing")], 10);
        assert_eq!(cut[0].pinyin, "yin hang");
        assert_eq!(cut[1].pinyin, "chong qing");
        // 切不出来时退回每个字的第一个读音。
        let fallback = hotwords_from_entries([("银行", "abc")], 10);
        assert_eq!(fallback[0].pinyin.split(' ').count(), 2);
        assert_ne!(fallback[0].pinyin, cut[0].pinyin.replace("hang", "abc"));
    }

    #[test]
    fn normalized_syllables_reserve_one_slot_per_token_boundary() {
        let syllables = normalized_syllables("a b c d e").unwrap();
        assert_eq!(syllables, ["a", "b", "c", "d", "e"]);
        assert_eq!(syllables.capacity(), 5);
    }

    #[test]
    fn fuzzy_keys_fold_the_listed_pairs_only() {
        assert_eq!(fuzzy("zhang"), fuzzy("zan"));
        assert_eq!(fuzzy("ning"), fuzzy("lin"));
        assert_eq!(fuzzy("sheng"), fuzzy("sen"));
        assert_ne!(fuzzy("zhang"), fuzzy("jiang"));
        assert_ne!(fuzzy("fan"), fuzzy("huan"));
        assert_eq!(fuzzy("ng"), "ng");
    }

    #[test]
    fn common_words_and_word_boundaries_are_protected_from_homophone_hijack() {
        let hotwords = [hotword("知界", "zhi jie")];
        assert_eq!(
            correct("这些都会被直接存到移动硬盘里", &hotwords),
            "这些都会被直接存到移动硬盘里"
        );
        assert_eq!(correct("字节跳动", &hotwords), "字节跳动");
        assert_eq!(correct("一直结束", &hotwords), "一直结束");
        assert_eq!(correct("知界和植界", &hotwords), "知界和知界");
    }

    #[test]
    fn tone_and_exact_syllable_matching_break_ties_across_competing_homophones() {
        // 即使「植界」(zhi2 jie4) 排在「知界」(zhi1 jie4) 前面，输入阴平+去声「枝界」(zhi1 jie4) 时声调更匹配的「知界」必须胜出。
        let hotwords = [hotword("植界", "zhi jie"), hotword("知界", "zhi jie")];
        assert_eq!(correct("枝届", &hotwords), "知界");
        assert_eq!(correct("值介", &hotwords), "植界");

        // 同声调同模糊键时，精确音节（zhang vs zhan）优于模糊平翘/前后鼻音。
        let syllable_ties = [hotword("詹三", "zhan san"), hotword("张三", "zhang san")];
        assert_eq!(correct("章三", &syllable_ties), "张三");
    }
}
