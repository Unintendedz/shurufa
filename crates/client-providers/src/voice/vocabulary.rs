//! 跨语种个人语音词表与别名纠错。
//!
//! 与只处理纯汉字拼音的 [`super::hotwords`] 互补：本模块同时承载英文专有名词、中英混排术语、
//! 代码标识符、文件名与音近别名映射，并提供两条消费路径：
//! 1. [`apply_deterministic`]：用于关闭润色或润色降级时的确定性别名替换与拼音热词纠偏；
//! 2. [`select_prompt_terms`]：按字面/拼音近似度、应用场景与权重筛选 Top-K 术语注入润色 Prompt，避免 Prompt 膨胀。

use super::hotwords::{self, Hotword};
use super::polish_context::VoiceContextSnapshot;
use super::postprocess::AppCategory;
use msime_client_base::bounded_io::read_bounded_file_with;
use msime_client_base::text::{has_disallowed_control_with_options, is_han_character};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 个人语音词表默认条数上限。
pub const DEFAULT_VOCABULARY_LIMIT: usize = 300;
/// 个人语音词表硬性条数上限。
pub const MAX_VOCABULARY_LIMIT: usize = 1_000;
/// 注入润色 Prompt 的术语默认上限与硬上限（防 9B 本地模型首字延迟抬升和术语硬凑）。
pub const DEFAULT_PROMPT_TERM_LIMIT: usize = 60;
pub const MAX_PROMPT_TERM_LIMIT: usize = 60;
/// 注入本地 ASR 解码上下文的高置信度热词默认上限与硬上限，控制声学偏置延迟并降低低噪复述风险。
pub const DEFAULT_ASR_BIAS_TERM_LIMIT: usize = 30;
pub const MAX_ASR_BIAS_TERM_LIMIT: usize = 40;
/// 偏好目录下自定义语音词表文件名。
pub const VOCABULARY_FILE_NAME: &str = "voice-vocabulary.json";
/// 自定义语音词表文件只读上限（1 MiB）。
pub const MAX_VOCABULARY_FILE_BYTES: u64 = 1 << 20;
/// 单条术语规范词或别名的最大字节长度。
const MAX_TERM_BYTES: usize = 128;
/// 单条快捷短语并入语音词表时的最大字符数（过滤整段模板）。
const MAX_QUICK_PHRASE_CHARS: usize = 32;

fn default_vocabulary_version() -> u32 {
    1
}

/// 单条跨语种语音术语，支持规范词、音近/错写别名、无声调拼音、场景分类、权重与来源标记。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VocabularyTerm {
    pub canonical: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub pinyin: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub weight: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

/// 从语音上屏后用户手动修改中提取出的单条候选纠错词。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnedCorrection {
    pub canonical: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub alias: String,
}

/// 单条已落盘的自动学习记录，附带修改前快照以支持气泡一键撤销。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnedTermRecord {
    pub canonical: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_term: Option<VocabularyTerm>,
}

/// 单次词条写入（新增或合并更新）结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertTermOutcome {
    pub term: VocabularyTerm,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_term: Option<VocabularyTerm>,
    pub changed: bool,
}

/// 事后编辑自动学词报告。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnCorrectionsReport {
    pub learned: Vec<LearnedTermRecord>,
}

/// 跨语种个人语音词表文档，与 `<preferences_directory>/voice-vocabulary.json` 结构一致。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceVocabulary {
    #[serde(default = "default_vocabulary_version")]
    pub version: u32,
    #[serde(default)]
    pub terms: Vec<VocabularyTerm>,
}

impl Default for VoiceVocabulary {
    fn default() -> Self {
        Self {
            version: default_vocabulary_version(),
            terms: Vec::new(),
        }
    }
}

impl VoiceVocabulary {
    /// 由词条列表构造词表文档。
    pub fn new(terms: Vec<VocabularyTerm>) -> Self {
        Self {
            version: default_vocabulary_version(),
            terms,
        }
    }

    /// 词表是否为空。
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }
}

/// 从拼音/英文/快捷短语词库分页读出的原始词条视图。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DictionaryEntryInput {
    pub key: String,
    pub value: String,
    pub weight: i64,
}

fn io_read_error(error: io::Error) -> String {
    format!("failed to read voice vocabulary: {error}")
}

/// 解析并规范化 `voice-vocabulary.json` 文本内容。
pub fn parse_vocabulary_json(content: &str) -> Result<VoiceVocabulary, String> {
    let parsed: VoiceVocabulary =
        serde_json::from_str(content).map_err(|_| "invalid voice vocabulary json".to_owned())?;
    Ok(VoiceVocabulary {
        version: if parsed.version == 0 {
            default_vocabulary_version()
        } else {
            parsed.version
        },
        terms: sanitize_terms(parsed.terms, MAX_VOCABULARY_LIMIT),
    })
}

/// 只读加载指定路径的自定义语音词表文件；文件不存在时视为空词表。
///
/// 采用普通有界原子读取，不加文件锁，满足跨平台文件锁门禁约束。
pub fn load_vocabulary_file(path: &Path) -> Result<VoiceVocabulary, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(VoiceVocabulary::default());
        }
        Err(error) => return Err(io_read_error(error)),
    };
    let bytes = read_bounded_file_with(
        file,
        MAX_VOCABULARY_FILE_BYTES,
        || "voice vocabulary file exceeds size limit".to_owned(),
        io_read_error,
    )?;
    let content =
        String::from_utf8(bytes).map_err(|_| "voice vocabulary file is not valid utf-8")?;
    parse_vocabulary_json(&content)
}

/// 只读加载 `<preferences_directory>/voice-vocabulary.json`；文件不存在时视为空词表。
pub fn load_from_preferences_dir(preferences_dir: &Path) -> Result<VoiceVocabulary, String> {
    load_vocabulary_file(&preferences_dir.join(VOCABULARY_FILE_NAME))
}

static VOCAB_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn normalize_term_source(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "manual" => "manual".to_owned(),
        "auto_learned" => "auto_learned".to_owned(),
        "dictionary" => "dictionary".to_owned(),
        _ => String::new(),
    }
}

/// 原子写入自定义语音词表文件：写同目录独立临时文件并 `sync_all` 后 `rename` 覆盖，不加文件锁。
pub fn save_vocabulary_file(path: &Path, vocab: &VoiceVocabulary) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "invalid voice vocabulary path".to_owned())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("failed to create voice vocabulary directory: {error}"))?;

    let normalized = VoiceVocabulary {
        version: if vocab.version == 0 {
            default_vocabulary_version()
        } else {
            vocab.version
        },
        terms: sanitize_terms(vocab.terms.clone(), MAX_VOCABULARY_LIMIT),
    };
    let bytes = serde_json::to_vec_pretty(&normalized)
        .map_err(|error| format!("failed to serialize voice vocabulary: {error}"))?;
    if bytes.len() as u64 > MAX_VOCABULARY_FILE_BYTES {
        return Err("voice vocabulary file exceeds size limit".to_owned());
    }

    let pid = std::process::id();
    let seq = VOCAB_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(".voice-vocabulary.{pid}.{stamp}.{seq}.tmp"));

    let write_result = (|| -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp_path)?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write voice vocabulary: {error}"));
    }
    if let Err(error) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to replace voice vocabulary: {error}"));
    }
    Ok(())
}

/// 原子写入 `<preferences_directory>/voice-vocabulary.json`。
pub fn save_to_preferences_dir(
    preferences_dir: &Path,
    vocab: &VoiceVocabulary,
) -> Result<(), String> {
    save_vocabulary_file(&preferences_dir.join(VOCABULARY_FILE_NAME), vocab)
}

/// 向 `<preferences_directory>/voice-vocabulary.json` 新增或合并更新单条术语。
pub fn upsert_term_in_preferences_dir(
    preferences_dir: &Path,
    raw_term: VocabularyTerm,
) -> Result<UpsertTermOutcome, String> {
    let mut sanitized = sanitize_terms(vec![raw_term], 1);
    let incoming = sanitized
        .pop()
        .ok_or_else(|| "invalid voice vocabulary term".to_owned())?;

    let mut vocab = load_from_preferences_dir(preferences_dir)?;
    let key = incoming.canonical.to_ascii_lowercase();
    if let Some(pos) = vocab
        .terms
        .iter()
        .position(|existing| existing.canonical.to_ascii_lowercase() == key)
    {
        let previous = vocab.terms[pos].clone();
        let mut updated = previous.clone();
        updated.canonical = incoming.canonical.clone();
        merge_aliases(&mut updated.aliases, &incoming.aliases, &updated.canonical);
        if !incoming.pinyin.is_empty() {
            updated.pinyin = incoming.pinyin.clone();
        } else if updated.pinyin.is_empty() {
            updated.pinyin = derive_han_pinyin(&updated.canonical).unwrap_or_default();
        }
        if !incoming.category.is_empty() {
            updated.category = incoming.category.clone();
        }
        updated.weight = updated.weight.max(incoming.weight);
        // 手动词条升级优先于自动学习标记；仅在原本无来源时补写新来源。
        if incoming.source == "manual" || updated.source.is_empty() {
            updated.source = incoming.source.clone();
        }
        let changed = updated != previous;
        if changed {
            vocab.terms[pos] = updated.clone();
            save_to_preferences_dir(preferences_dir, &vocab)?;
        }
        return Ok(UpsertTermOutcome {
            term: updated,
            previous_term: Some(previous),
            changed,
        });
    }

    vocab.terms.insert(0, incoming.clone());
    vocab.terms.truncate(MAX_VOCABULARY_LIMIT);
    save_to_preferences_dir(preferences_dir, &vocab)?;
    Ok(UpsertTermOutcome {
        term: incoming,
        previous_term: None,
        changed: true,
    })
}

/// 从 `<preferences_directory>/voice-vocabulary.json` 删除指定规范词（忽略 ASCII 大小写）。
pub fn remove_term_in_preferences_dir(
    preferences_dir: &Path,
    canonical: &str,
) -> Result<bool, String> {
    let target = canonical.trim();
    if target.is_empty() {
        return Ok(false);
    }
    let mut vocab = load_from_preferences_dir(preferences_dir)?;
    let before = vocab.terms.len();
    let target_lower = target.to_ascii_lowercase();
    vocab
        .terms
        .retain(|term| term.canonical.to_ascii_lowercase() != target_lower);
    let removed = vocab.terms.len() != before;
    if removed {
        save_to_preferences_dir(preferences_dir, &vocab)?;
    }
    Ok(removed)
}

/// 撤销一次词条写入：若 `previous_term` 为空则删除该词条，否则精确恢复为修改前的原词条。
pub fn restore_term_in_preferences_dir(
    preferences_dir: &Path,
    canonical: &str,
    previous_term: Option<VocabularyTerm>,
) -> Result<(), String> {
    let target = canonical.trim();
    if target.is_empty() {
        return Ok(());
    }
    let mut vocab = load_from_preferences_dir(preferences_dir)?;
    let target_lower = target.to_ascii_lowercase();
    let existing_pos = vocab
        .terms
        .iter()
        .position(|term| term.canonical.to_ascii_lowercase() == target_lower);

    match (existing_pos, previous_term) {
        (Some(pos), Some(prev)) => {
            if let Some(restored) = sanitize_terms(vec![prev], 1).pop() {
                vocab.terms[pos] = restored;
                save_to_preferences_dir(preferences_dir, &vocab)?;
            }
        }
        (None, Some(prev)) => {
            if let Some(restored) = sanitize_terms(vec![prev], 1).pop() {
                vocab.terms.insert(0, restored);
                vocab.terms.truncate(MAX_VOCABULARY_LIMIT);
                save_to_preferences_dir(preferences_dir, &vocab)?;
            }
        }
        (Some(pos), None) => {
            vocab.terms.remove(pos);
            save_to_preferences_dir(preferences_dir, &vocab)?;
        }
        (None, None) => {}
    }
    Ok(())
}

fn normalize_edit_box_text(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|&ch| {
            !matches!(
                ch,
                '\u{FFFC}' | '\u{FEFF}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}'
            )
        })
        .collect()
}

fn is_ascii_term_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.')
}

fn is_edge_trim_punct(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            ',' | '.'
                | '!'
                | '?'
                | ';'
                | ':'
                | '"'
                | '\''
                | '`'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '，'
                | '。'
                | '！'
                | '？'
                | '；'
                | '：'
                | '、'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '…'
        )
}

fn has_meaningful_letter_or_han(text: &str) -> bool {
    text.chars()
        .any(|ch| ch.is_ascii_alphabetic() || is_han_character(ch))
}

fn trim_edge_punct(text: &str) -> &str {
    text.trim_matches(is_edge_trim_punct)
}

/// 从语音上屏后用户的局部手动修改中提取高置信度纠错词条（纯函数，无网络、无 I/O）。
///
/// 内置严格误收护栏：忽略清空发送、大段重写、纯句尾续写、纯删除、纯标点/纯数字改动与单字汉字替换。
pub fn extract_edit_corrections(
    inserted_text: &str,
    original_box: &str,
    edited_box: &str,
) -> Vec<LearnedCorrection> {
    let inserted = normalize_edit_box_text(inserted_text);
    let inserted_trimmed = inserted.trim();
    if inserted_trimmed.is_empty() {
        return Vec::new();
    }

    let edited = normalize_edit_box_text(edited_box);
    if edited.trim().is_empty() {
        return Vec::new();
    }

    let original = if original_box.trim().is_empty() {
        inserted.clone()
    } else {
        normalize_edit_box_text(original_box)
    };
    if original == edited {
        return Vec::new();
    }

    // 确认 `inserted` 确实位于原始输入框内，防止把用户在别处段落的编辑误当成语音纠错。
    let Some(ins_byte_start) = original.find(inserted_trimmed) else {
        return Vec::new();
    };
    let ins_char_start = original[..ins_byte_start].chars().count();
    let ins_char_len = inserted_trimmed.chars().count();
    let ins_char_end = ins_char_start + ins_char_len;

    let orig_chars: Vec<char> = original.chars().collect();
    let edit_chars: Vec<char> = edited.chars().collect();

    let mut prefix = 0usize;
    let min_len = orig_chars.len().min(edit_chars.len());
    while prefix < min_len && orig_chars[prefix] == edit_chars[prefix] {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < (min_len - prefix)
        && orig_chars[orig_chars.len() - 1 - suffix] == edit_chars[edit_chars.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut old_start = prefix;
    let mut old_end = orig_chars.len() - suffix;
    let mut new_start = prefix;
    let mut new_end = edit_chars.len() - suffix;

    // 改动必须与刚语音上屏的文本区间相交。
    if old_end < ins_char_start || old_start > ins_char_end {
        return Vec::new();
    }

    // 若改动落在 ASCII 词内部（如 `claude`→`Claude`、`Shurfa`→`Shurufa`、`Claudee`→`Claude`），
    // 对称向外扩展到完整 ASCII 词边界。
    let touches_ascii = orig_chars[old_start..old_end]
        .iter()
        .chain(edit_chars[new_start..new_end].iter())
        .any(|&ch| ch.is_ascii_alphanumeric())
        || (old_start > 0
            && orig_chars[old_start - 1].is_ascii_alphanumeric()
            && old_end < orig_chars.len()
            && orig_chars[old_end].is_ascii_alphanumeric());
    if touches_ascii {
        while old_start > 0
            && new_start > 0
            && is_ascii_term_char(orig_chars[old_start - 1])
            && orig_chars[old_start - 1] == edit_chars[new_start - 1]
        {
            old_start -= 1;
            new_start -= 1;
        }
        while old_end < orig_chars.len()
            && new_end < edit_chars.len()
            && is_ascii_term_char(orig_chars[old_end])
            && orig_chars[old_end] == edit_chars[new_end]
        {
            old_end += 1;
            new_end += 1;
        }
    } else if old_end.saturating_sub(old_start) == 1 && new_end.saturating_sub(new_start) == 1 {
        // 单字同音汉字改动按词边界外扩为完整短词（如「用直界教育」→「用知界教育」扩出「直界」→「知界」），
        // 同时严格拦截「的/得」「在/再」等语法虚词与非同音语义改写。
        if let Some((left_ext, right_ext)) =
            expand_single_han_correction(&orig_chars, &edit_chars, old_start, new_start)
        {
            old_start -= left_ext;
            new_start -= left_ext;
            old_end += right_ext;
            new_end += right_ext;
        }
    }

    // 拦截纯续写、纯删除及大段重写。
    let old_span_len = old_end.saturating_sub(old_start);
    let new_span_len = new_end.saturating_sub(new_start);
    if old_span_len == 0 || new_span_len == 0 || old_span_len > 24 || new_span_len > 36 {
        return Vec::new();
    }
    if ins_char_len > 12 && old_span_len * 2 > ins_char_len {
        return Vec::new();
    }

    let raw_old: String = orig_chars[old_start..old_end].iter().collect();
    let raw_new: String = edit_chars[new_start..new_end].iter().collect();
    if raw_old.contains('\n') || raw_new.contains('\n') {
        return Vec::new();
    }

    let old_token = trim_edge_punct(&raw_old);
    let new_token = trim_edge_punct(&raw_new);
    if old_token.is_empty()
        || new_token.is_empty()
        || old_token == new_token
        || new_token.contains("://")
        || !has_meaningful_letter_or_han(old_token)
        || !has_meaningful_letter_or_han(new_token)
    {
        return Vec::new();
    }

    let new_has_ascii = new_token.chars().any(|ch| ch.is_ascii_alphabetic());
    let old_chars_count = old_token.chars().count();
    let new_chars_count = new_token.chars().count();

    if new_has_ascii {
        if !(2..=40).contains(&new_chars_count)
            || !(2..=40).contains(&old_chars_count)
            || new_token.split_whitespace().count() > 3
            || old_token.split_whitespace().count() > 4
        {
            return Vec::new();
        }
        let alias = if old_token.eq_ignore_ascii_case(new_token) {
            String::new()
        } else {
            old_token.to_owned()
        };
        return vec![LearnedCorrection {
            canonical: new_token.to_owned(),
            alias,
        }];
    }

    // 纯中文/非 ASCII 纠错采用更严格门控：必须 2..=8 字完整词、不含空白和内部标点、不互为简单删增子串。
    let is_clean_han_term = |s: &str| {
        let count = s.chars().count();
        (2..=8).contains(&count)
            && s.chars()
                .all(|ch| is_han_character(ch) || ch.is_ascii_digit())
            && s.chars().any(is_han_character)
    };
    if !is_clean_han_term(old_token) || !is_clean_han_term(new_token) {
        return Vec::new();
    }
    if old_token.contains(new_token) || new_token.contains(old_token) {
        return Vec::new();
    }
    if hotwords::is_common_word(old_token) && hotwords::is_common_word(new_token) {
        return Vec::new();
    }

    vec![LearnedCorrection {
        canonical: new_token.to_owned(),
        alias: old_token.to_owned(),
    }]
}

fn is_han_edit_separator(ch: char) -> bool {
    matches!(
        ch,
        '的' | '地'
            | '得'
            | '了'
            | '着'
            | '过'
            | '吗'
            | '呢'
            | '吧'
            | '啊'
            | '哦'
            | '呀'
            | '嘛'
            | '啦'
            | '哇'
            | '和'
            | '与'
            | '及'
            | '并'
            | '而'
            | '或'
            | '把'
            | '被'
            | '给'
            | '让'
            | '向'
            | '对'
            | '为'
            | '以'
            | '从'
            | '到'
            | '在'
            | '再'
            | '是'
            | '有'
            | '没'
            | '不'
            | '也'
            | '都'
            | '就'
            | '还'
            | '才'
            | '很'
            | '太'
            | '更'
            | '最'
            | '只'
            | '这'
            | '那'
            | '哪'
            | '谁'
            | '我'
            | '你'
            | '他'
            | '她'
            | '它'
            | '们'
            | '用'
            | '学'
            | '看'
            | '写'
            | '说'
            | '听'
            | '测'
            | '做'
            | '作'
            | '打'
            | '开'
            | '关'
            | '买'
            | '吃'
            | '找'
            | '来'
            | '去'
            | '要'
            | '能'
            | '会'
            | '可'
            | '想'
            | '查'
            | '改'
            | '换'
            | '删'
            | '存'
            | '放'
            | '加'
            | '发'
            | '收'
            | '带'
            | '问'
            | '跑'
            | '读'
    )
}

fn chars_share_fuzzy_syllable(a: char, b: char) -> bool {
    let readings_a: Vec<String> = hotwords::toned_readings(a)
        .into_iter()
        .map(|(plain, _)| hotwords::fuzzy_syllable_key(&plain))
        .collect();
    hotwords::toned_readings(b)
        .into_iter()
        .map(|(plain, _)| hotwords::fuzzy_syllable_key(&plain))
        .any(|key| readings_a.contains(&key))
}

fn expand_single_han_correction(
    orig_chars: &[char],
    edit_chars: &[char],
    old_start: usize,
    new_start: usize,
) -> Option<(usize, usize)> {
    let old_ch = *orig_chars.get(old_start)?;
    let new_ch = *edit_chars.get(new_start)?;
    if !is_han_character(old_ch) || !is_han_character(new_ch) {
        return None;
    }
    if is_han_edit_separator(new_ch) {
        return None;
    }
    if !chars_share_fuzzy_syllable(old_ch, new_ch) {
        return None;
    }

    let new_end = new_start + 1;
    let max_left = (0..=2)
        .take_while(|&l| {
            l == 0
                || (old_start >= l
                    && new_start >= l
                    && is_han_character(edit_chars[new_start - l])
                    && !is_han_edit_separator(edit_chars[new_start - l]))
        })
        .last()
        .unwrap_or(0);
    let max_right = (0..=2)
        .take_while(|&r| {
            r == 0
                || (old_start + r < orig_chars.len()
                    && new_start + r < edit_chars.len()
                    && is_han_character(edit_chars[new_start + r])
                    && !is_han_edit_separator(edit_chars[new_start + r]))
        })
        .last()
        .unwrap_or(0);

    let is_common_pair = |chars: &[char], idx: usize| -> bool {
        chars
            .get(idx..idx + 2)
            .is_some_and(|pair| hotwords::is_common_word(&pair.iter().collect::<String>()))
    };

    type SingleHanExpansionRank = (usize, usize, usize, usize);
    let mut best: Option<(SingleHanExpansionRank, (usize, usize))> = None;
    for l in 0..=max_left {
        for r in 0..=max_right {
            let total_len = 1 + l + r;
            if !(2..=4).contains(&total_len) {
                continue;
            }
            let span_start = new_start - l;
            let span_end = new_end + r;
            // 统计扩词窗口左右边界是否腰斩了外部常见双字词。
            let mut boundary_splits = 0usize;
            if span_start > 0 && is_common_pair(edit_chars, span_start - 1) {
                boundary_splits += 1;
            }
            if span_end < edit_chars.len() && is_common_pair(edit_chars, span_end - 1) {
                boundary_splits += 1;
            }
            // 同时若右侧紧邻一个完整常用双字词但被我们向右多吞了 1 个字，也记为越界分割。
            if r >= 1 && is_common_pair(edit_chars, new_end) {
                boundary_splits += 1;
            }
            if l >= 1 && new_start >= 2 && is_common_pair(edit_chars, new_start - 2) {
                boundary_splits += 1;
            }

            let expanded_new: String = edit_chars[span_start..span_end].iter().collect();
            let new_is_common = usize::from(hotwords::is_common_word(&expanded_new));
            // 优先零腰斩常用词边界、优先短精确双字/三字完整词、同优时右侧补全优先。
            let rank = (boundary_splits, new_is_common, total_len, l);
            let replace = best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank);
            if replace {
                best = Some((rank, (l, r)));
            }
        }
    }

    best.and_then(|((boundary_splits, _, _, _), ext)| (boundary_splits <= 1).then_some(ext))
}

/// 从一次事后编辑提取纠错词、去重并原子写入 `<preferences_directory>/voice-vocabulary.json`。
pub fn learn_corrections_in_preferences_dir(
    preferences_dir: &Path,
    inserted_text: &str,
    original_box: &str,
    edited_box: &str,
) -> Result<LearnCorrectionsReport, String> {
    let candidates = extract_edit_corrections(inserted_text, original_box, edited_box);
    if candidates.is_empty() {
        return Ok(LearnCorrectionsReport::default());
    }

    let mut report = LearnCorrectionsReport::default();
    for candidate in candidates.into_iter().take(2) {
        // 防别名毒化：绝不把现代汉语常用词（如「直接」「职业」）写入别名做盲替换，
        // 仅保留 `canonical` 供 ASR 声学偏置与 LLM 润色提示使用。
        let suppress_common_alias = !candidate.alias.is_empty()
            && candidate.alias.chars().all(is_han_character)
            && hotwords::is_common_word(&candidate.alias);
        let stored_alias = if suppress_common_alias {
            String::new()
        } else {
            candidate.alias.clone()
        };
        let mut aliases = Vec::new();
        if !stored_alias.is_empty() {
            aliases.push(stored_alias.clone());
        }
        let outcome = upsert_term_in_preferences_dir(
            preferences_dir,
            VocabularyTerm {
                canonical: candidate.canonical.clone(),
                aliases,
                pinyin: String::new(),
                category: String::new(),
                weight: 800,
                source: "auto_learned".to_owned(),
            },
        )?;
        if outcome.changed {
            report.learned.push(LearnedTermRecord {
                canonical: outcome.term.canonical,
                alias: stored_alias,
                previous_term: outcome.previous_term,
            });
        }
    }
    Ok(report)
}

/// 融合自定义语音词表、用户拼音词库、英文词库与快捷短语，去重并按优先级排序截断。
///
/// 自定义 `voice-vocabulary.json` 享有最高合并优先级，同词形（忽略 ASCII 大小写）合并时保留自定义规范写法与别名。
pub fn build_vocabulary(
    custom: Option<&VoiceVocabulary>,
    pinyin_entries: &[DictionaryEntryInput],
    english_entries: &[DictionaryEntryInput],
    quick_phrase_entries: &[DictionaryEntryInput],
    limit: usize,
) -> VoiceVocabulary {
    let cap = limit.min(MAX_VOCABULARY_LIMIT);
    if cap == 0 {
        return VoiceVocabulary::default();
    }

    // 键为去首尾空白并转小写的规范词，值为 `(是否来自自定义文件, 词条)`。
    let mut merged: HashMap<String, (bool, VocabularyTerm)> = HashMap::new();

    if let Some(custom_vocab) = custom {
        for raw_term in sanitize_terms(custom_vocab.terms.clone(), MAX_VOCABULARY_LIMIT) {
            let key = raw_term.canonical.to_ascii_lowercase();
            merged
                .entry(key)
                .and_modify(|(is_custom, existing)| {
                    *is_custom = true;
                    existing.weight = existing.weight.max(raw_term.weight);
                    if existing.pinyin.is_empty() && !raw_term.pinyin.is_empty() {
                        existing.pinyin = raw_term.pinyin.clone();
                    }
                    if existing.category.is_empty() && !raw_term.category.is_empty() {
                        existing.category = raw_term.category.clone();
                    }
                    merge_aliases(
                        &mut existing.aliases,
                        &raw_term.aliases,
                        &existing.canonical,
                    );
                })
                .or_insert((true, raw_term));
        }
    }

    // 用户拼音词库：复用 `hotwords` 的汉字筛选与拼音规整逻辑，保留原始权重。
    let mut pinyin_weights: HashMap<String, i64> = HashMap::new();
    for entry in pinyin_entries {
        let value = entry.value.trim();
        if !value.is_empty() {
            pinyin_weights
                .entry(value.to_owned())
                .and_modify(|weight| *weight = (*weight).max(entry.weight))
                .or_insert(entry.weight);
        }
    }
    let normalized_hotwords = hotwords::hotwords_from_entries(
        pinyin_entries
            .iter()
            .map(|entry| (entry.value.as_str(), entry.key.as_str())),
        MAX_VOCABULARY_LIMIT,
    );
    for hotword in normalized_hotwords {
        let weight = pinyin_weights.get(&hotword.text).copied().unwrap_or(0);
        let key = hotword.text.to_ascii_lowercase();
        merged
            .entry(key)
            .and_modify(|(_, existing)| {
                if existing.pinyin.is_empty() {
                    existing.pinyin = hotword.pinyin.clone();
                }
                existing.weight = existing.weight.max(weight);
            })
            .or_insert_with(|| {
                (
                    false,
                    VocabularyTerm {
                        canonical: hotword.text,
                        aliases: Vec::new(),
                        pinyin: hotword.pinyin,
                        category: "pinyin".to_owned(),
                        weight,
                        source: "dictionary".to_owned(),
                    },
                )
            });
    }

    // 用户英文词库：保留至少 2 字符的有效英文/专有词形。
    for entry in english_entries {
        let Some(canonical) = clean_single_line_token(&entry.value) else {
            continue;
        };
        if canonical.chars().count() < 2 {
            continue;
        }
        let key = canonical.to_ascii_lowercase();
        merged
            .entry(key)
            .and_modify(|(_, existing)| {
                existing.weight = existing.weight.max(entry.weight);
            })
            .or_insert_with(|| {
                (
                    false,
                    VocabularyTerm {
                        canonical,
                        aliases: Vec::new(),
                        pinyin: String::new(),
                        category: "english".to_owned(),
                        weight: entry.weight,
                        source: "dictionary".to_owned(),
                    },
                )
            });
    }

    // 快捷短语：仅吸纳简短单行术语（2..=32 字符），跳过长模板和整段文本。
    for entry in quick_phrase_entries {
        let Some(canonical) = clean_single_line_token(&entry.value) else {
            continue;
        };
        let char_count = canonical.chars().count();
        if !(2..=MAX_QUICK_PHRASE_CHARS).contains(&char_count) {
            continue;
        }
        let derived_pinyin = derive_han_pinyin(&canonical).unwrap_or_default();
        let key = canonical.to_ascii_lowercase();
        merged
            .entry(key)
            .and_modify(|(_, existing)| {
                existing.weight = existing.weight.max(entry.weight);
                if existing.pinyin.is_empty() && !derived_pinyin.is_empty() {
                    existing.pinyin = derived_pinyin.clone();
                }
            })
            .or_insert_with(|| {
                (
                    false,
                    VocabularyTerm {
                        canonical,
                        aliases: Vec::new(),
                        pinyin: derived_pinyin,
                        category: "quick_phrase".to_owned(),
                        weight: entry.weight,
                        source: "dictionary".to_owned(),
                    },
                )
            });
    }

    let mut items: Vec<(bool, VocabularyTerm)> = merged.into_values().collect();
    items.sort_by(|(custom_a, term_a), (custom_b, term_b)| {
        custom_b
            .cmp(custom_a)
            .then_with(|| term_b.weight.cmp(&term_a.weight))
            .then_with(|| term_a.canonical.cmp(&term_b.canonical))
    });
    items.truncate(cap);
    VoiceVocabulary::new(items.into_iter().map(|(_, term)| term).collect())
}

/// 确定性应用跨语种词表：先按别名与大小写规范做最长非重叠匹配，再调用拼音热词纠偏高权重中文词条。
pub fn apply_deterministic(text: &str, vocab: &VoiceVocabulary) -> String {
    apply_deterministic_terms(text, &vocab.terms)
}

/// 直接基于术语切片执行确定性别名替换与拼音热词纠偏。
pub fn apply_deterministic_terms(text: &str, terms: &[VocabularyTerm]) -> String {
    if text.is_empty() || terms.is_empty() {
        return text.to_owned();
    }
    let after_aliases = apply_alias_and_casing_rules(text, terms);
    apply_pinyin_hotwords(&after_aliases, terms)
}

/// 依据 `raw_text` 字面/编辑距离/拼音近似度、应用场景与权重筛选 Top-K 术语，供润色 Prompt 注入。
///
/// `max_terms` 自动封顶至 [`MAX_PROMPT_TERM_LIMIT`]（60），防止 Prompt 膨胀引发延迟上升与硬凑术语。
pub fn select_prompt_terms(
    raw_text: &str,
    app_category: AppCategory,
    vocab: &VoiceVocabulary,
    max_terms: usize,
) -> Vec<String> {
    let cap = max_terms.min(MAX_PROMPT_TERM_LIMIT);
    if cap == 0 || vocab.terms.is_empty() {
        return Vec::new();
    }

    let raw_lower = raw_text.to_ascii_lowercase();
    let raw_ascii_tokens = extract_ascii_tokens(raw_text);
    let raw_chars: Vec<char> = raw_text.chars().collect();
    let raw_han_set: HashSet<char> = raw_chars
        .iter()
        .copied()
        .filter(|&ch| is_han_character(ch))
        .collect();
    let raw_toned_readings: Vec<Option<CharTonedReadings>> = raw_chars
        .iter()
        .map(|&ch| is_han_character(ch).then(|| hotwords::toned_readings(ch)))
        .collect();
    let raw_fuzzy_sounds: Vec<Option<Vec<String>>> = raw_toned_readings
        .iter()
        .map(|opt| {
            opt.as_ref().map(|readings| {
                let mut keys = Vec::with_capacity(readings.len());
                for (plain, _) in readings {
                    let key = hotwords::fuzzy_syllable_key(plain);
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
                keys
            })
        })
        .collect();
    let raw_initials: Vec<Option<Vec<char>>> = raw_fuzzy_sounds
        .iter()
        .map(|sounds| {
            sounds.as_ref().map(|list| {
                let mut initials = Vec::with_capacity(list.len());
                for syllable in list {
                    if let Some(first) = syllable.chars().next() {
                        if !initials.contains(&first) {
                            initials.push(first);
                        }
                    }
                }
                initials
            })
        })
        .collect();

    let mut seen = HashSet::new();
    let mut scored: Vec<(i64, i64, String)> = Vec::with_capacity(vocab.terms.len());

    for term in &vocab.terms {
        let canonical = term.canonical.trim();
        if canonical.is_empty() || !seen.insert(canonical.to_ascii_lowercase()) {
            continue;
        }
        let mut score: i64 = 0;

        // 1. 字面或别名直接命中（最高相关度）。
        let canonical_lower = canonical.to_ascii_lowercase();
        let direct_hit = (!raw_lower.is_empty() && raw_lower.contains(&canonical_lower))
            || term.aliases.iter().any(|alias| {
                let alias_trimmed = alias.trim();
                !alias_trimmed.is_empty() && raw_lower.contains(&alias_trimmed.to_ascii_lowercase())
            });
        if direct_hit {
            score += 1_000;
        }

        // 2. 中文拼音模糊读音、声调重合加分、首字母序列与汉字重叠度。
        let canonical_han: Vec<char> = canonical
            .chars()
            .filter(|&ch| is_han_character(ch))
            .collect();
        if canonical_han.len() >= 2 {
            let term_syllables = term_fuzzy_syllables(term);
            if !term_syllables.is_empty() {
                let tone_matches = max_fuzzy_window_tone_matches(
                    &raw_toned_readings,
                    &raw_fuzzy_sounds,
                    term,
                    &canonical_han,
                    &term_syllables,
                );
                if let Some(tone_hits) = tone_matches {
                    // 按声调重合度附加 +18/字 加分，仅靠规范词自身排序，绝不向模型暴露拼音后缀。
                    score += 800 + (tone_hits as i64) * 18;
                } else {
                    let term_initials: Vec<char> = term_syllables
                        .iter()
                        .filter_map(|syllable| syllable.chars().next())
                        .collect();
                    if term_initials.len() >= 2
                        && matches_initial_window(&raw_initials, &term_initials)
                    {
                        score += 350;
                    }
                }
            }
            let shared_han = canonical_han
                .iter()
                .filter(|ch| raw_han_set.contains(ch))
                .count()
                .min(4) as i64;
            score += shared_han * 120;
        }

        // 3. 英文/代码词与原始转写中 ASCII 词元的编辑距离与前缀近似度。
        if !raw_ascii_tokens.is_empty() {
            let mut candidate_tokens = extract_ascii_tokens(canonical);
            for alias in &term.aliases {
                candidate_tokens.extend(extract_ascii_tokens(alias));
            }
            let mut best_latin_score: i64 = 0;
            for cand in &candidate_tokens {
                if cand.len() < 2 {
                    continue;
                }
                for token in &raw_ascii_tokens {
                    if token == cand {
                        best_latin_score = best_latin_score.max(900);
                        break;
                    }
                    let max_len = token.len().max(cand.len());
                    let min_len = token.len().min(cand.len());
                    if max_len <= 48 && min_len >= 3 {
                        let dist = levenshtein(token, cand);
                        let close_enough = (dist == 1 && max_len >= 4)
                            || (dist <= 2 && max_len >= 6 && dist * 3 <= max_len);
                        if close_enough {
                            best_latin_score = best_latin_score.max(550 - (dist as i64) * 80);
                        } else if shared_prefix_len(token, cand) >= 3 {
                            best_latin_score = best_latin_score.max(220);
                        }
                    }
                }
            }
            score += best_latin_score;
        }

        // 4. 应用场景分类加分。
        score += category_affinity_bonus(&term.category, app_category);

        // 5. 词条权重基础分（封顶避免单条权重压垮上下文命中）。
        score += term.weight.clamp(0, 10_000) / 100;

        scored.push((score, term.weight, canonical.to_owned()));
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    scored.truncate(cap);
    scored.into_iter().map(|(_, _, text)| text).collect()
}

/// 从 `VoiceContextSnapshot` 提取动态专有名词与技术标识符实体，用于本地 ASR 声学上下文偏置。
///
/// 当 `context.is_secure_field` 为真时返回空集合，绝不向任何推理组件传递受保护输入框上下文。
pub fn extract_context_entities(context: &VoiceContextSnapshot) -> Vec<String> {
    const MAX_CONTEXT_ENTITIES: usize = 12;
    if context.is_secure_field {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(MAX_CONTEXT_ENTITIES);
    let mut seen = HashSet::new();
    let push_entity = |raw: &str, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if out.len() >= MAX_CONTEXT_ENTITIES {
            return;
        }
        let Some(cleaned) = clean_single_line_token(raw) else {
            return;
        };
        let char_count = cleaned.chars().count();
        if !(2..=40).contains(&char_count) {
            return;
        }
        if cleaned.chars().all(is_han_character) && hotwords::is_common_word(&cleaned) {
            return;
        }
        let key = cleaned.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(cleaned);
        }
    };

    let collect_from_text = |text: &str,
                             include_unquoted_han: bool,
                             out: &mut Vec<String>,
                             seen: &mut HashSet<String>| {
        if text.trim().is_empty() || out.len() >= MAX_CONTEXT_ENTITIES {
            return;
        }
        for quoted in extract_quoted_context_terms(text) {
            push_entity(&quoted, out, seen);
        }
        for ident in extract_distinctive_ascii_entities(text) {
            push_entity(&ident, out, seen);
        }
        if include_unquoted_han {
            for han_phrase in extract_non_common_han_entities(text) {
                push_entity(&han_phrase, out, seen);
            }
        }
    };

    // 1. 窗口标题与选区优先提取：支持中英专名与标题内双词品牌组合。
    collect_from_text(&context.window_title, true, &mut out, &mut seen);
    collect_from_text(&context.selected_text, true, &mut out, &mut seen);

    // 2. 光标前后文与可见屏幕文本（截断窗口防止长页面无谓扫描）：仅提取引号词与技术标识符。
    let preceding_tail = tail_chars(&context.preceding_text, 200);
    let following_head = head_chars(&context.following_text, 200);
    let visible_head = head_chars(&context.visible_screen_text, 600);
    collect_from_text(preceding_tail, false, &mut out, &mut seen);
    collect_from_text(following_head, false, &mut out, &mut seen);
    collect_from_text(visible_head, false, &mut out, &mut seen);

    out
}

/// 筛选送入本地 ASR 解码上下文的高置信度热词列表：仅吸纳非打字词库来源（`manual`/`auto_learned` 等）
/// 的高权重自定义词与动态上下文实体，默认上限 [`DEFAULT_ASR_BIAS_TERM_LIMIT`]（30）。
pub fn select_asr_bias_terms(
    vocab: &VoiceVocabulary,
    context: Option<&VoiceContextSnapshot>,
    max_terms: usize,
) -> Vec<String> {
    if context.is_some_and(|ctx| ctx.is_secure_field) {
        return Vec::new();
    }
    let cap = max_terms.min(MAX_ASR_BIAS_TERM_LIMIT);
    if cap == 0 {
        return Vec::new();
    }

    let context_entities = context.map_or_else(Vec::new, extract_context_entities);
    let context_haystack = context
        .filter(|ctx| !ctx.is_secure_field)
        .map(|ctx| {
            format!(
                "{}\n{}\n{}\n{}",
                ctx.window_title, ctx.selected_text, ctx.preceding_text, ctx.visible_screen_text
            )
            .to_ascii_lowercase()
        })
        .unwrap_or_default();

    let mut seen_custom = HashSet::new();
    let mut custom_ranked: Vec<(bool, bool, bool, i64, String)> = Vec::new();
    for term in &vocab.terms {
        if term.source == "dictionary" || term.weight < 0 {
            continue;
        }
        let Some(canonical) = clean_single_line_token(&term.canonical) else {
            continue;
        };
        let char_count = canonical.chars().count();
        if !(2..=40).contains(&char_count) {
            continue;
        }
        if canonical.chars().all(is_han_character)
            && hotwords::is_common_word(&canonical)
            && term.source != "manual"
        {
            continue;
        }
        let key = canonical.to_ascii_lowercase();
        if !seen_custom.insert(key.clone()) {
            continue;
        }
        let context_hit = !context_haystack.is_empty() && context_haystack.contains(&key);
        let is_manual = term.source == "manual";
        let is_explicit = term.source == "manual" || term.source == "auto_learned";
        custom_ranked.push((context_hit, is_manual, is_explicit, term.weight, canonical));
    }

    custom_ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| a.4.cmp(&b.4))
    });

    // 为当前屏幕上下文实体预留不超过一半配额，其余优先装满人工与高权重自定义热词。
    let reserved_context = context_entities.len().min(cap / 2);
    let custom_primary_quota = cap.saturating_sub(reserved_context);

    let mut result = Vec::with_capacity(cap);
    let mut seen_out = HashSet::new();
    for (_, _, _, _, canonical) in custom_ranked.iter().take(custom_primary_quota) {
        if seen_out.insert(canonical.to_ascii_lowercase()) {
            result.push(canonical.clone());
        }
    }
    for entity in &context_entities {
        if result.len() >= cap {
            break;
        }
        if seen_out.insert(entity.to_ascii_lowercase()) {
            result.push(entity.clone());
        }
    }
    for (_, _, _, _, canonical) in custom_ranked.iter().skip(custom_primary_quota) {
        if result.len() >= cap {
            break;
        }
        if seen_out.insert(canonical.to_ascii_lowercase()) {
            result.push(canonical.clone());
        }
    }
    result
}

fn head_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => &text[..idx],
        None => text,
    }
}

fn tail_chars(text: &str, max_chars: usize) -> &str {
    let total = text.chars().count();
    if total <= max_chars {
        return text;
    }
    match text.char_indices().nth(total - max_chars) {
        Some((idx, _)) => &text[idx..],
        None => text,
    }
}

fn extract_quoted_context_terms(text: &str) -> Vec<String> {
    const PAIRS: [(char, char); 4] = [('「', '」'), ('『', '』'), ('《', '》'), ('“', '”')];
    let mut result = Vec::new();
    for &(open, close) in &PAIRS {
        let mut rest = text;
        while let Some(start_idx) = rest.find(open) {
            let after_open = &rest[start_idx + open.len_utf8()..];
            let Some(end_idx) = after_open.find(close) else {
                break;
            };
            let candidate = after_open[..end_idx].trim();
            let char_count = candidate.chars().count();
            if (2..=12).contains(&char_count)
                && !candidate.contains('\n')
                && candidate
                    .chars()
                    .any(|ch| ch.is_ascii_alphabetic() || is_han_character(ch))
            {
                result.push(candidate.to_owned());
            }
            rest = &after_open[end_idx + close.len_utf8()..];
        }
    }
    result
}

fn extract_distinctive_ascii_entities(text: &str) -> Vec<String> {
    const IGNORE_UPPER: &[&str] = &[
        "Untitled", "Loading", "Error", "Warning", "Window", "Settings", "System", "Document",
        "Tab",
    ];
    let mut raw_spans: Vec<(usize, usize, String)> = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(s) = start.take() {
            raw_spans.push((s, idx, text[s..idx].to_owned()));
        }
    }
    if let Some(s) = start {
        raw_spans.push((s, text.len(), text[s..].to_owned()));
    }

    let cleaned_spans: Vec<(usize, usize, String)> = raw_spans
        .into_iter()
        .filter_map(|(s, e, raw)| {
            let trimmed = raw.trim_matches(|ch| matches!(ch, '.' | '-' | '_'));
            if !(2..=36).contains(&trimmed.len())
                || !trimmed.chars().any(|c| c.is_ascii_alphabetic())
            {
                return None;
            }
            if IGNORE_UPPER.contains(&trimmed) {
                return None;
            }
            Some((s, e, trimmed.to_owned()))
        })
        .collect();

    let mut entities = Vec::new();
    // 识别形如「T3 Code」「Pi Agent」的紧邻首字母大写双词组合。
    for pair in cleaned_spans.windows(2) {
        let (_, end_a, ref a) = pair[0];
        let (start_b, _, ref b) = pair[1];
        if start_b.saturating_sub(end_a) == 1
            && &text[end_a..start_b] == " "
            && a.len() <= 12
            && b.len() <= 14
            && a.as_bytes()[0].is_ascii_uppercase()
            && b.as_bytes()[0].is_ascii_uppercase()
            && (a.len() <= 4 || a.bytes().any(|c| c.is_ascii_digit()))
        {
            entities.push(format!("{a} {b}"));
        }
    }

    for (_, _, token) in cleaned_spans {
        let has_upper = token.bytes().any(|b| b.is_ascii_uppercase());
        let has_digit = token.bytes().any(|b| b.is_ascii_digit());
        let has_ident_punct = token.bytes().any(|b| matches!(b, b'_' | b'-' | b'.'));
        if has_upper || (has_digit && token.len() >= 2) || (has_ident_punct && token.len() >= 4) {
            entities.push(token);
        }
    }
    entities
}

fn extract_non_common_han_entities(text: &str) -> Vec<String> {
    let mut entities = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if is_han_character(ch) && !is_han_edit_separator(ch) {
            current.push(ch);
        } else if !current.is_empty() {
            let count = current.chars().count();
            if (2..=6).contains(&count) && !hotwords::is_common_word(&current) {
                entities.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        }
    }
    if !current.is_empty() {
        let count = current.chars().count();
        if (2..=6).contains(&count) && !hotwords::is_common_word(&current) {
            entities.push(current);
        }
    }
    entities
}

/// 清洗单行术语文本：去首尾空白、拒控制字符与超长词条。
fn clean_single_line_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_TERM_BYTES
        || has_disallowed_control_with_options(trimmed, false)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn sanitize_terms(terms: Vec<VocabularyTerm>, limit: usize) -> Vec<VocabularyTerm> {
    let mut result = Vec::with_capacity(terms.len().min(limit));
    let mut seen = HashSet::new();
    for term in terms {
        if result.len() >= limit {
            break;
        }
        let Some(canonical) = clean_single_line_token(&term.canonical) else {
            continue;
        };
        let key = canonical.to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let mut aliases = Vec::new();
        merge_aliases(&mut aliases, &term.aliases, &canonical);
        let pinyin = clean_single_line_token(&term.pinyin)
            .or_else(|| derive_han_pinyin(&canonical))
            .unwrap_or_default();
        let category = clean_single_line_token(&term.category)
            .map(|cat| cat.to_ascii_lowercase())
            .unwrap_or_default();
        let source = normalize_term_source(&term.source);
        result.push(VocabularyTerm {
            canonical,
            aliases,
            pinyin,
            category,
            weight: term.weight,
            source,
        });
    }
    result
}

fn merge_aliases(target: &mut Vec<String>, incoming: &[String], canonical: &str) {
    let canonical_lower = canonical.to_ascii_lowercase();
    for alias in incoming {
        let Some(cleaned) = clean_single_line_token(alias) else {
            continue;
        };
        let alias_lower = cleaned.to_ascii_lowercase();
        if alias_lower == canonical_lower {
            continue;
        }
        if !target
            .iter()
            .any(|existing| existing.to_ascii_lowercase() == alias_lower)
        {
            target.push(cleaned);
        }
    }
}

struct AliasRule {
    pattern_lower: Vec<char>,
    canonical: String,
    require_left_ascii_boundary: bool,
    require_right_ascii_boundary: bool,
    is_explicit_alias: bool,
    weight: i64,
}

fn is_ascii_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// 判断规范词本身是否具有值得自动恢复的特殊大小写或标识符结构（如 `Shurufa`、`Next.js`、`AGENTS.md`）。
fn canonical_needs_case_restore(canonical: &str) -> bool {
    let chars: Vec<char> = canonical.chars().collect();
    if chars.len() < 2 {
        return false;
    }
    let has_ascii_alpha = chars.iter().any(char::is_ascii_alphabetic);
    if !has_ascii_alpha {
        return false;
    }
    let has_upper = chars.iter().any(char::is_ascii_uppercase);
    let has_ident_punct = chars
        .iter()
        .any(|ch| matches!(ch, '.' | '_' | '-' | '/' | '+'));
    has_upper || has_ident_punct
}

fn apply_alias_and_casing_rules(text: &str, terms: &[VocabularyTerm]) -> String {
    let mut rules: Vec<AliasRule> = Vec::new();
    for term in terms {
        if term.weight < 0 {
            continue;
        }
        let Some(canonical) = clean_single_line_token(&term.canonical) else {
            continue;
        };
        // 规范词自身若有大写/标识结构，加入大小写保真规则（同时防短别名切碎已正确的长规范词）。
        if canonical_needs_case_restore(&canonical) {
            let pat: Vec<char> = canonical
                .chars()
                .map(|ch| ch.to_ascii_lowercase())
                .collect();
            if pat.len() >= 2 {
                let left_bound = pat.first().copied().is_some_and(is_ascii_word_char);
                let right_bound = pat.last().copied().is_some_and(is_ascii_word_char);
                rules.push(AliasRule {
                    pattern_lower: pat,
                    canonical: canonical.clone(),
                    require_left_ascii_boundary: left_bound,
                    require_right_ascii_boundary: right_bound,
                    is_explicit_alias: false,
                    weight: term.weight,
                });
            }
        }
        for alias in &term.aliases {
            let Some(cleaned) = clean_single_line_token(alias) else {
                continue;
            };
            // 防常见词别名毒化：即使历史词表残留常见现代汉语别名，也不允许无语境硬替换常见词。
            if cleaned.chars().all(is_han_character) && hotwords::is_common_word(&cleaned) {
                continue;
            }
            let pat: Vec<char> = cleaned.chars().map(|ch| ch.to_ascii_lowercase()).collect();
            // 中文别名与英文别名均要求长度 >= 2，避免单字误替换。
            if pat.len() < 2 {
                continue;
            }
            let left_bound = pat.first().copied().is_some_and(is_ascii_word_char);
            let right_bound = pat.last().copied().is_some_and(is_ascii_word_char);
            rules.push(AliasRule {
                pattern_lower: pat,
                canonical: canonical.clone(),
                require_left_ascii_boundary: left_bound,
                require_right_ascii_boundary: right_bound,
                is_explicit_alias: true,
                weight: term.weight,
            });
        }
    }
    if rules.is_empty() {
        return text.to_owned();
    }

    // 最长模式优先；同长度时显式别名与高权重优先。
    rules.sort_by(|a, b| {
        b.pattern_lower
            .len()
            .cmp(&a.pattern_lower.len())
            .then_with(|| b.is_explicit_alias.cmp(&a.is_explicit_alias))
            .then_with(|| b.weight.cmp(&a.weight))
    });

    let chars: Vec<char> = text.chars().collect();
    let lower_chars: Vec<char> = chars.iter().map(|ch| ch.to_ascii_lowercase()).collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;

    'outer: while index < chars.len() {
        for rule in &rules {
            let len = rule.pattern_lower.len();
            let end = index + len;
            if end > chars.len() {
                continue;
            }
            if lower_chars[index..end] != rule.pattern_lower[..] {
                continue;
            }
            if rule.require_left_ascii_boundary && index > 0 && is_ascii_word_char(chars[index - 1])
            {
                continue;
            }
            if rule.require_right_ascii_boundary
                && end < chars.len()
                && is_ascii_word_char(chars[end])
            {
                continue;
            }
            out.push_str(&rule.canonical);
            index = end;
            continue 'outer;
        }
        out.push(chars[index]);
        index += 1;
    }

    out
}

/// 将自定义个人词表中的纯汉字词条按权重降序送入 `hotwords::correct` 执行拼音模糊纠偏。
///
/// 来自打字用户词库与分段造词的弱证据词条（`source == "dictionary"`）绝不参与无语境硬替换，
/// 仅用于向润色模型提供 `<vocabulary>` 上下文提示。
fn apply_pinyin_hotwords(text: &str, terms: &[VocabularyTerm]) -> String {
    let mut han_terms: Vec<(&VocabularyTerm, i64)> = terms
        .iter()
        .filter(|term| {
            let trimmed = term.canonical.trim();
            term.source != "dictionary"
                && term.weight >= 0
                && trimmed.chars().count() >= 2
                && trimmed.chars().all(is_han_character)
        })
        .map(|term| (term, term.weight))
        .collect();
    if han_terms.is_empty() {
        return text.to_owned();
    }
    han_terms.sort_by_key(|a| std::cmp::Reverse(a.1));
    let hotwords: Vec<Hotword> = hotwords::hotwords_from_entries(
        han_terms
            .iter()
            .map(|(term, _)| (term.canonical.as_str(), term.pinyin.as_str())),
        MAX_VOCABULARY_LIMIT,
    );
    if hotwords.is_empty() {
        return text.to_owned();
    }
    hotwords::correct(text, &hotwords)
}

fn derive_han_pinyin(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 2 || !chars.iter().all(|&ch| is_han_character(ch)) {
        return None;
    }
    let hotwords = hotwords::hotwords_from_entries([(text, "")], 1);
    hotwords.into_iter().next().map(|hw| hw.pinyin)
}

fn normalize_pinyin_syllable(syllable: &str) -> String {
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

fn term_plain_syllables(term: &VocabularyTerm) -> Vec<String> {
    if !term.pinyin.trim().is_empty() {
        let parsed: Vec<String> = term
            .pinyin
            .split(|ch: char| ch.is_whitespace() || ch == '\'' || ch == '-')
            .map(normalize_pinyin_syllable)
            .filter(|syllable| !syllable.is_empty())
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    term.canonical
        .chars()
        .filter(|&ch| is_han_character(ch))
        .filter_map(|ch| {
            hotwords::toned_readings(ch)
                .into_iter()
                .next()
                .map(|(p, _)| p)
        })
        .collect()
}

fn term_fuzzy_syllables(term: &VocabularyTerm) -> Vec<String> {
    term_plain_syllables(term)
        .into_iter()
        .map(|syllable| hotwords::fuzzy_syllable_key(&syllable))
        .collect()
}

type CharTonedReadings = Vec<(String, Option<u8>)>;

fn max_fuzzy_window_tone_matches(
    raw_toned: &[Option<CharTonedReadings>],
    raw_fuzzy: &[Option<Vec<String>>],
    term: &VocabularyTerm,
    canonical_han: &[char],
    term_fuzzy: &[String],
) -> Option<usize> {
    if term_fuzzy.is_empty() || term_fuzzy.len() > raw_fuzzy.len() {
        return None;
    }
    let plain_syllables = term_plain_syllables(term);
    let term_tones = if plain_syllables.len() == canonical_han.len() {
        hotwords::word_primary_tones(canonical_han, &plain_syllables)
    } else {
        vec![None; term_fuzzy.len()]
    };

    let mut best: Option<usize> = None;
    for start in 0..=raw_fuzzy.len() - term_fuzzy.len() {
        let matched = term_fuzzy.iter().enumerate().all(|(offset, key)| {
            raw_fuzzy[start + offset]
                .as_ref()
                .is_some_and(|options| options.contains(key))
        });
        if !matched {
            continue;
        }
        let mut tone_hits = 0usize;
        for (offset, key) in term_fuzzy.iter().enumerate() {
            let Some(target_tone) = term_tones.get(offset).copied().flatten() else {
                continue;
            };
            let hit = raw_toned[start + offset].as_ref().is_some_and(|options| {
                options.iter().any(|(plain, tone)| {
                    *tone == Some(target_tone) && hotwords::fuzzy_syllable_key(plain) == *key
                })
            });
            if hit {
                tone_hits += 1;
            }
        }
        best = Some(best.map_or(tone_hits, |prev| prev.max(tone_hits)));
    }
    best
}

fn matches_initial_window(haystack: &[Option<Vec<char>>], needle: &[char]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    for start in 0..=haystack.len() - needle.len() {
        let matched = needle.iter().enumerate().all(|(offset, key)| {
            haystack[start + offset]
                .as_ref()
                .is_some_and(|options| options.contains(key))
        });
        if matched {
            return true;
        }
    }
    false
}

/// 提取小写 ASCII 词元（同时拆分 CamelCase 与 `_`/`-`/`.` 子词便于近似匹配）。
fn extract_ascii_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            push_split_ascii_tokens(&current, &mut tokens);
            current.clear();
        }
    }
    if !current.is_empty() {
        push_split_ascii_tokens(&current, &mut tokens);
    }
    tokens
}

fn push_split_ascii_tokens(raw: &str, out: &mut Vec<String>) {
    let whole = raw.to_ascii_lowercase();
    if whole.len() >= 2 && !out.contains(&whole) {
        out.push(whole);
    }
    // 拆分 CamelCase 子词（如 `OpenRouter` -> `open`, `router`）。
    let bytes = raw.as_bytes();
    let mut start = 0;
    for index in 1..bytes.len() {
        let prev_lower = bytes[index - 1].is_ascii_lowercase();
        let curr_upper = bytes[index].is_ascii_uppercase();
        if prev_lower && curr_upper {
            let piece = raw[start..index].to_ascii_lowercase();
            if piece.len() >= 2 && !out.contains(&piece) {
                out.push(piece);
            }
            start = index;
        }
    }
    if start > 0 {
        let piece = raw[start..].to_ascii_lowercase();
        if piece.len() >= 2 && !out.contains(&piece) {
            out.push(piece);
        }
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    let mut prev: Vec<usize> = (0..=b_bytes.len()).collect();
    let mut curr = vec![0; b_bytes.len() + 1];
    for (i, &ac) in a_bytes.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in b_bytes.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_bytes.len()]
}

fn shared_prefix_len(a: &str, b: &str) -> usize {
    a.bytes()
        .zip(b.bytes())
        .take_while(|(left, right)| left == right)
        .count()
}

fn category_affinity_bonus(category: &str, app_category: AppCategory) -> i64 {
    let cat = category.trim().to_ascii_lowercase();
    if cat.is_empty() {
        return 0;
    }
    let matched = match app_category {
        AppCategory::TerminalIde => matches!(
            cat.as_str(),
            "tech" | "code" | "dev" | "cli" | "tool" | "programming" | "product" | "english"
        ),
        AppCategory::AiChat => matches!(
            cat.as_str(),
            "ai" | "model" | "tech" | "product" | "tool" | "dev"
        ),
        AppCategory::Im => matches!(
            cat.as_str(),
            "person" | "contact" | "name" | "chat" | "product" | "brand"
        ),
        AppCategory::Mail => matches!(
            cat.as_str(),
            "person" | "company" | "org" | "business" | "product" | "brand"
        ),
        AppCategory::BrowserDoc => matches!(
            cat.as_str(),
            "product" | "doc" | "tech" | "brand" | "company"
        ),
        AppCategory::General => matches!(cat.as_str(), "product" | "brand" | "person" | "tech"),
    };
    if matched {
        150
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(canonical: &str, aliases: &[&str], category: &str, weight: i64) -> VocabularyTerm {
        VocabularyTerm {
            canonical: canonical.to_owned(),
            aliases: aliases.iter().map(|s| (*s).to_owned()).collect(),
            pinyin: String::new(),
            category: category.to_owned(),
            weight,
            source: String::new(),
        }
    }

    #[test]
    fn loads_missing_file_as_empty_and_parses_valid_json() {
        let dir = tempfile::tempdir().unwrap();
        let empty = load_from_preferences_dir(dir.path()).unwrap();
        assert!(empty.is_empty());
        assert_eq!(empty.version, 1);

        let payload = r#"{
            "version": 1,
            "terms": [
                {
                    "canonical": "Shurufa",
                    "aliases": ["舒鲁法", "shuru fa", "Shurufa"],
                    "category": "Product",
                    "weight": 120
                },
                {
                    "canonical": "水杉输入法",
                    "aliases": ["水山输入法"],
                    "weight": 90
                }
            ]
        }"#;
        std::fs::write(dir.path().join(VOCABULARY_FILE_NAME), payload).unwrap();
        let loaded = load_from_preferences_dir(dir.path()).unwrap();
        assert_eq!(loaded.terms.len(), 2);
        assert_eq!(loaded.terms[0].canonical, "Shurufa");
        assert_eq!(loaded.terms[0].aliases, ["舒鲁法", "shuru fa"]);
        assert_eq!(loaded.terms[0].category, "product");
        assert_eq!(loaded.terms[1].pinyin, "shui shan shu ru fa");
    }

    #[test]
    fn build_vocabulary_merges_three_sources_with_custom_priority() {
        let custom = VoiceVocabulary::new(vec![term("Shurufa", &["舒鲁法"], "product", 100)]);
        let pinyin = [DictionaryEntryInput {
            key: "ming'tian'ke'ji".to_owned(),
            value: "明天科技".to_owned(),
            weight: 80,
        }];
        let english = [
            DictionaryEntryInput {
                key: "shurufa".to_owned(),
                value: "shurufa".to_owned(),
                weight: 500,
            },
            DictionaryEntryInput {
                key: "playwright".to_owned(),
                value: "Playwright".to_owned(),
                weight: 60,
            },
        ];
        let quick = [
            DictionaryEntryInput {
                key: "ns".to_owned(),
                value: "NovaSync".to_owned(),
                weight: 70,
            },
            DictionaryEntryInput {
                key: "long".to_owned(),
                value: "这是一条非常长的快捷短语模板用于测试长度上限过滤不会被收进语音词表里面去"
                    .to_owned(),
                weight: 999,
            },
        ];

        let vocab = build_vocabulary(Some(&custom), &pinyin, &english, &quick, 10);
        // 自定义 `Shurufa` 保留大小写与别名，不被英文词库小写覆盖。
        assert_eq!(vocab.terms[0].canonical, "Shurufa");
        assert_eq!(vocab.terms[0].aliases, ["舒鲁法"]);
        assert_eq!(vocab.terms[0].weight, 500);
        assert!(vocab.terms.iter().any(|item| item.canonical == "明天科技"));
        assert!(vocab
            .terms
            .iter()
            .any(|item| item.canonical == "Playwright"));
        assert!(vocab.terms.iter().any(|item| item.canonical == "NovaSync"));
        assert!(!vocab
            .terms
            .iter()
            .any(|item| item.canonical.starts_with("这是一条非常长")));
    }

    #[test]
    fn apply_deterministic_enforces_ascii_word_boundaries_and_longest_match() {
        let vocab = VoiceVocabulary::new(vec![
            term("Claude", &["cloud"], "ai", 100),
            term("Django", &["江狗"], "tech", 100),
            term("payload", &["配乐的"], "tech", 90),
            term("API Key", &["apik", "a p i k"], "tech", 100),
            term("AcmeCheck", &["acme"], "product", 100),
            term("水杉输入法", &[], "product", 100),
        ]);

        // `Cloud` 命中，但 `Cloudflare` / `iCloud` 受词边界保护不被误改。
        let text = "我用Cloud和江狗检查配乐的，顺便看Cloudflare和iCloud，还有a p i k和水山输入法";
        let out = apply_deterministic(text, &vocab);
        assert_eq!(
            out,
            "我用Claude和Django检查payload，顺便看Cloudflare和iCloud，还有API Key和水杉输入法"
        );
    }

    #[test]
    fn apply_deterministic_ignores_single_char_aliases_and_preserves_canonical_case() {
        let vocab = VoiceVocabulary::new(vec![
            term("DeepSeek", &["深", "d"], "ai", 100),
            term("AGENTS.md", &[], "code", 90),
        ]);
        // 单字中文与单字母别名必须被忽略，不破坏正文；规范词大小写自动恢复。
        let out = apply_deterministic("深入检查 deepseek 和 agents.md 文件", &vocab);
        assert_eq!(out, "深入检查 DeepSeek 和 AGENTS.md 文件");
    }

    #[test]
    fn select_prompt_terms_ranks_by_relevance_category_and_caps_at_60() {
        let mut terms = vec![
            term("Django", &["江狗"], "tech", 50),
            term("Cloudflare", &[], "tech", 40),
            term("水杉输入法", &[], "product", 30),
            term("NovaSync", &[], "tech", 20),
            term("晨曦餐厅", &[], "chat", 90),
        ];
        for i in 0..80 {
            terms.push(term(&format!("ExtraTerm{i:02}"), &[], "misc", 10));
        }
        let vocab = VoiceVocabulary::new(terms);

        let selected = select_prompt_terms(
            "用江狗接入 Cloudfare，再测一下水山输入法",
            AppCategory::TerminalIde,
            &vocab,
            100,
        );
        assert_eq!(selected.len(), MAX_PROMPT_TERM_LIMIT);
        // 别名命中、编辑距离近似命中、模糊拼音命中均排在前列。
        let top4 = &selected[..4];
        assert!(top4.contains(&"Django".to_owned()), "top4={top4:?}");
        assert!(top4.contains(&"Cloudflare".to_owned()), "top4={top4:?}");
        assert!(top4.contains(&"水杉输入法".to_owned()), "top4={top4:?}");
    }

    #[test]
    fn extract_edit_corrections_captures_high_precision_replacements_and_filters_noise() {
        // 1. 中文音译错词改英文专有名词
        assert_eq!(
            extract_edit_corrections(
                "我觉得用可劳德写代码很快",
                "早安，我觉得用可劳德写代码很快",
                "早安，我觉得用Claude写代码很快"
            ),
            vec![LearnedCorrection {
                canonical: "Claude".to_owned(),
                alias: "可劳德".to_owned(),
            }]
        );

        // 2. 英文漏字/拼写纠错（自动按 ASCII 词边界展开）
        assert_eq!(
            extract_edit_corrections("测试 Shurfa 语音", "测试 Shurfa 语音", "测试 Shurufa 语音"),
            vec![LearnedCorrection {
                canonical: "Shurufa".to_owned(),
                alias: "Shurfa".to_owned(),
            }]
        );

        // 3. 英文大小写规范纠错（alias 置空，不写冗余同拼写别名）
        assert_eq!(
            extract_edit_corrections("打开 claude 看看", "打开 claude 看看", "打开 Claude 看看"),
            vec![LearnedCorrection {
                canonical: "Claude".to_owned(),
                alias: String::new(),
            }]
        );

        // 4. 多词英文产品名纠错
        assert_eq!(
            extract_edit_corrections(
                "看看 t3cod 的结果",
                "看看 t3cod 的结果",
                "看看 T3 Code 的结果"
            ),
            vec![LearnedCorrection {
                canonical: "T3 Code".to_owned(),
                alias: "t3cod".to_owned(),
            }]
        );

        // 5. 2~8 字纯中文完整词替换（无单字截断歧义）
        assert_eq!(
            extract_edit_corrections(
                "帮我装一下舒鲁法看看",
                "帮我装一下舒鲁法看看",
                "帮我装一下水杉看看"
            ),
            vec![LearnedCorrection {
                canonical: "水杉".to_owned(),
                alias: "舒鲁法".to_owned(),
            }]
        );

        // 6. 护栏：清空发送、纯续写、纯删除、整句重写、单字替换、纯标点改动均必须忽略
        assert!(extract_edit_corrections("测试句子", "测试句子", "").is_empty());
        assert!(
            extract_edit_corrections("帮我跑单测", "帮我跑单测", "帮我跑单测顺便看看日志")
                .is_empty()
        );
        assert!(extract_edit_corrections(
            "我觉得这个方案很不错",
            "我觉得这个方案很不错",
            "我觉得这个方案不错"
        )
        .is_empty());
        assert!(extract_edit_corrections(
            "今天下午两点钟我们开个会同步一下下周排期",
            "今天下午两点钟我们开个会同步一下下周排期",
            "明天上午直接上线吧"
        )
        .is_empty());
        assert!(extract_edit_corrections("你做的很好", "你做的很好", "你做得很好").is_empty());
        assert!(extract_edit_corrections("好的", "好的", "好的！").is_empty());
    }

    #[test]
    fn vocabulary_persistence_learn_dedup_and_undo_restore_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        // 首次自动学词写入 voice-vocabulary.json
        let first = learn_corrections_in_preferences_dir(
            dir.path(),
            "用可劳德跑一次回归",
            "用可劳德跑一次回归",
            "用Claude跑一次回归",
        )
        .unwrap();
        assert_eq!(first.learned.len(), 1);
        assert_eq!(first.learned[0].canonical, "Claude");
        assert_eq!(first.learned[0].alias, "可劳德");
        assert!(first.learned[0].previous_term.is_none());

        let loaded = load_from_preferences_dir(dir.path()).unwrap();
        assert_eq!(loaded.terms.len(), 1);
        assert_eq!(loaded.terms[0].source, "auto_learned");
        assert_eq!(loaded.terms[0].aliases, ["可劳德"]);

        // 同一词条+别名重复学词不再重复触发提示
        let dup = learn_corrections_in_preferences_dir(
            dir.path(),
            "用可劳德跑一次回归",
            "用可劳德跑一次回归",
            "用Claude跑一次回归",
        )
        .unwrap();
        assert!(dup.learned.is_empty());

        // 再学同一个词的新别名：记录 previous_term，撤销可精确还原旧状态而非误删整条
        let second = learn_corrections_in_preferences_dir(
            dir.path(),
            "用克劳德跑一次回归",
            "用克劳德跑一次回归",
            "用Claude跑一次回归",
        )
        .unwrap();
        assert_eq!(second.learned.len(), 1);
        assert!(second.learned[0].previous_term.is_some());
        let after_second = load_from_preferences_dir(dir.path()).unwrap();
        assert_eq!(after_second.terms[0].aliases, ["可劳德", "克劳德"]);

        restore_term_in_preferences_dir(
            dir.path(),
            &second.learned[0].canonical,
            second.learned[0].previous_term.clone(),
        )
        .unwrap();
        let after_undo_second = load_from_preferences_dir(dir.path()).unwrap();
        assert_eq!(after_undo_second.terms[0].aliases, ["可劳德"]);

        // 撤销首次新增：彻底移除词条
        restore_term_in_preferences_dir(
            dir.path(),
            &first.learned[0].canonical,
            first.learned[0].previous_term.clone(),
        )
        .unwrap();
        assert!(load_from_preferences_dir(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn dictionary_source_terms_inform_prompt_hints_without_deterministic_homophone_overwrite() {
        let pinyin = [DictionaryEntryInput {
            key: "zhi'jie".to_owned(),
            value: "知界".to_owned(),
            weight: 10_001,
        }];
        let vocab = build_vocabulary(None, &pinyin, &[], &[], 10);
        assert_eq!(vocab.terms.len(), 1);
        assert_eq!(vocab.terms[0].source, "dictionary");
        assert_eq!(
            apply_deterministic("这些都会被直接存到新硬盘", &vocab),
            "这些都会被直接存到新硬盘"
        );
        let hints = select_prompt_terms("知界存到硬盘", AppCategory::AiChat, &vocab, 10);
        assert_eq!(hints, vec!["知界".to_owned()]);
    }

    #[test]
    fn select_prompt_terms_breaks_homophone_ties_by_tone_without_injecting_pinyin() {
        let vocab = VoiceVocabulary::new(vec![
            VocabularyTerm {
                canonical: "植界".to_owned(),
                aliases: Vec::new(),
                pinyin: "zhi jie".to_owned(),
                category: String::new(),
                weight: 900,
                source: "manual".to_owned(),
            },
            VocabularyTerm {
                canonical: "知界".to_owned(),
                aliases: Vec::new(),
                pinyin: "zhi jie".to_owned(),
                category: String::new(),
                weight: 800,
                source: "manual".to_owned(),
            },
        ]);
        // 原文「枝届」(zhi1 jie4) 声调完全命中「知界」(zhi1 jie4)，排在更高权重异调词「植界」之前，且不带拼音括号。
        let hints = select_prompt_terms("今天枝届更新", AppCategory::General, &vocab, 10);
        assert_eq!(hints, vec!["知界".to_owned(), "植界".to_owned()]);
        assert!(hints.iter().all(|item| !item.contains('(')));
    }

    #[test]
    fn select_asr_bias_terms_combines_custom_and_context_entities_and_clears_on_secure_field() {
        let dict_term = VocabularyTerm {
            canonical: "普通打字词条".to_owned(),
            aliases: Vec::new(),
            pinyin: String::new(),
            category: "pinyin".to_owned(),
            weight: 10_000,
            source: "dictionary".to_owned(),
        };
        let manual_term = VocabularyTerm {
            canonical: "知界教育".to_owned(),
            aliases: Vec::new(),
            pinyin: "zhi jie jiao yu".to_owned(),
            category: String::new(),
            weight: 900,
            source: "manual".to_owned(),
        };
        let vocab = VoiceVocabulary::new(vec![dict_term, manual_term]);

        let context = VoiceContextSnapshot {
            window_title: "T3 Code — 「知界」架构讨论".to_owned(),
            selected_text: "Pi Agent / Antigravity".to_owned(),
            preceding_text: "请用 Codex 看看".to_owned(),
            following_text: String::new(),
            visible_screen_text: String::new(),
            is_secure_field: false,
            ..VoiceContextSnapshot::default()
        };
        let terms = select_asr_bias_terms(&vocab, Some(&context), DEFAULT_ASR_BIAS_TERM_LIMIT);
        assert!(terms.contains(&"知界教育".to_owned()));
        assert!(terms.contains(&"知界".to_owned()));
        assert!(terms.contains(&"T3 Code".to_owned()));
        assert!(terms.contains(&"Pi Agent".to_owned()));
        assert!(terms.contains(&"Antigravity".to_owned()));
        assert!(terms.contains(&"Codex".to_owned()));
        assert!(!terms.contains(&"普通打字词条".to_owned()));

        let mut secure = context;
        secure.is_secure_field = true;
        assert!(
            select_asr_bias_terms(&vocab, Some(&secure), DEFAULT_ASR_BIAS_TERM_LIMIT).is_empty()
        );
    }

    #[test]
    fn single_han_edit_expands_to_word_boundary_and_blocks_common_word_alias_poisoning() {
        // 1. 单字声母/声调改字按常用词边界展开：「用直界教育」→「用知界教育」抽出「直界」→「知界」
        assert_eq!(
            extract_edit_corrections(
                "今天学直界教育模型",
                "今天学直界教育模型",
                "今天学知界教育模型"
            ),
            vec![LearnedCorrection {
                canonical: "知界".to_owned(),
                alias: "直界".to_owned(),
            }]
        );
        // 2. 右侧有常用词时向左补齐完整词：「测试水山输入法」→「测试水杉输入法」抽出「水山」→「水杉」
        assert_eq!(
            extract_edit_corrections("测试水山输入法", "测试水山输入法", "测试水杉输入法"),
            vec![LearnedCorrection {
                canonical: "水杉".to_owned(),
                alias: "水山".to_owned(),
            }]
        );

        // 3. 常见词（「直接」）修改为自定义词（「知界」）时：仅保留 canonical 供 ASR/LLM 偏置，不写 aliases；
        //    并且确定性词表规则也拒绝执行常见词别名硬替换。
        let dir = tempfile::tempdir().unwrap();
        let report = learn_corrections_in_preferences_dir(
            dir.path(),
            "都能直接教育",
            "都能直接教育",
            "都能知界教育",
        )
        .unwrap();
        assert_eq!(report.learned.len(), 1);
        assert_eq!(report.learned[0].canonical, "知界");
        assert!(report.learned[0].alias.is_empty());
        let loaded = load_from_preferences_dir(dir.path()).unwrap();
        assert_eq!(loaded.terms[0].canonical, "知界");
        assert!(loaded.terms[0].aliases.is_empty());

        let legacy_poisoned = VoiceVocabulary::new(vec![VocabularyTerm {
            canonical: "知界".to_owned(),
            aliases: vec!["直接".to_owned(), "直界".to_owned()],
            pinyin: "zhi jie".to_owned(),
            category: String::new(),
            weight: 800,
            source: "auto_learned".to_owned(),
        }]);
        assert_eq!(
            apply_deterministic("直接存到硬盘，不经过直界", &legacy_poisoned),
            "直接存到硬盘，不经过知界"
        );
    }
}
