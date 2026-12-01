//! 常驻进程只读取当前拼音，每次返回至多一条完整的中文写法。
use anyhow::{Context, Result};
use chime_decoder::{DecodeContext, LatticeDecoder, MatchKind};
use chime_lexicon::{Lexicon, UserStore};
use chime_neural::{BeamSearchConfig, SafetensorsReranker, ScoringMode};
use chime_phonetics::ShuangpinScheme;
use std::collections::{BTreeSet, HashMap};
use std::io::{self, BufRead, Write};
use std::path::Path;

// 逐字验证万象全拼；用户手打的隔音符必须落在两个字之间。
fn matches_reading(word: &str, keys: &str, readings: &HashMap<char, Vec<&str>>) -> bool {
    let mut ends = BTreeSet::from([0]);
    for ch in word.chars() {
        let Some(forms) = readings.get(&ch) else {
            return false;
        };
        let mut next = BTreeSet::new();
        for end in ends {
            let offset = end + usize::from(end > 0 && keys.as_bytes().get(end) == Some(&b'\''));
            for form in forms {
                if keys[offset..].starts_with(form) {
                    next.insert(offset + form.len());
                }
            }
        }
        if next.is_empty() {
            return false;
        }
        ends = next;
    }
    ends.contains(&keys.len())
}

fn main() -> Result<()> {
    let assets = std::env::args_os().nth(1).context("缺少模型目录")?;
    let assets = Path::new(&assets);
    let mut model = SafetensorsReranker::load_dir(&assets.join("neural"))?;
    let mut lex = Lexicon::with_core_grammar();
    lex.mount_compiled_mmap(&assets.join("core.imedict"))?;
    let decoder = LatticeDecoder::new();
    let user = UserStore::new();
    let table = std::fs::read_to_string(assets.join("readings.tsv"))?;
    let readings = table
        .lines()
        .filter_map(|line| {
            let (ch, forms) = line.split_once('\t')?;
            Some((ch.chars().next()?, forms.split_whitespace().collect()))
        })
        .collect();
    let context = DecodeContext {
        left_context: "",
        app_bundle_id: "",
        scheme: ShuangpinScheme::Full,
        fuzzy: Default::default(),
        pangu_spacing: true,
        uppercase_triggers_english: true,
        english_auto_correct: true,
        now_epoch_secs: 0,
    };
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let keys = line?;
        let mut suggestion = String::new();
        if !keys.is_empty() && keys.bytes().all(|b| b.is_ascii_lowercase() || b == b'\'') {
            // 沿用官方评测的完整跨度词典提议和束宽。模型只能补一条读音完全吻合的首选。
            let mut proposals = Vec::new();
            for item in decoder.decode(&keys, &lex, &user, &context) {
                if item.consumed_bytes != keys.len()
                    || proposals.iter().any(|(word, _, _)| word == &item.text)
                {
                    continue;
                }
                let channel = match item.kind {
                    MatchKind::Exact => (0.0, true),
                    MatchKind::Fuzzy => (-(context.fuzzy.fuzzy_penalty + 0.85), false),
                    MatchKind::TypoCorrected => {
                        (BeamSearchConfig::default().swap_channel_cost, false)
                    }
                    _ => continue,
                };
                proposals.push((item.text, channel.0, channel.1));
                if proposals.len() == 8 {
                    break;
                }
            }
            if let Some(item) = model
                .decode_constrained_with_proposals(
                    "",
                    "",
                    &keys,
                    context.scheme,
                    context.fuzzy,
                    true,
                    ScoringMode::ClosedSentence,
                    8,
                    &proposals,
                )
                .into_iter()
                .next()
                && item.is_exact
                && item.text.chars().count() > 1
                && matches_reading(&item.text, &keys, &readings)
            {
                suggestion = item.text;
            }
        }
        writeln!(stdout, "{suggestion}")?;
        stdout.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_each_character_and_explicit_boundary() {
        let forms = HashMap::from([
            ('先', vec!["xian"]),
            ('西', vec!["xi"]),
            ('安', vec!["an"]),
            ('行', vec!["xing", "hang"]),
        ]);
        assert!(matches_reading("西安", "xi'an", &forms));
        assert!(matches_reading("西安", "xian", &forms));
        assert!(matches_reading("行", "hang", &forms));
        assert!(!matches_reading("先", "xi'an", &forms));
        assert!(!matches_reading("西安", "xianx", &forms));
        assert!(!matches_reading("新", "xin", &forms));
    }
}
