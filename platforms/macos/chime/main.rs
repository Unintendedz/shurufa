//! 常驻进程只读取当前拼音，每次返回至多一条完整的中文写法。
use anyhow::{Context, Result};
use chime_decoder::{DecodeContext, LatticeDecoder, MatchKind};
use chime_lexicon::{Lexicon, UserStore};
use chime_neural::{BeamSearchConfig, SafetensorsReranker, ScoringMode};
use chime_phonetics::ShuangpinScheme;
use std::io::{self, BufRead, Read, Write};
use std::path::Path;

#[path = "../../../shared/chime/readings.rs"]
mod reading_table;
use reading_table::Readings;

/// 排名进程只对已有候选打分，不能把前文中的字续写到本次上屏。
fn rank(model: &mut SafetensorsReranker, packet: &str, readings: &Readings) -> Option<u8> {
    let mut fields = packet.split('\0');
    let left = fields.next()?.trim();
    let keys = fields.next()?;
    if left.is_empty() || keys.is_empty() {
        return None;
    }
    let (indices, words): (Vec<_>, Vec<_>) = fields
        .enumerate()
        .filter(|(_, word)| readings.matches(word, keys))
        .map(|(index, word)| (index, word.to_owned()))
        .unzip();
    if words.len() < 2 {
        return None;
    }
    let scores =
        model.score_candidates_with_scoring_mode(left, "", &words, ScoringMode::OpenContextual);
    let best = scores
        .iter()
        .copied()
        .filter(|s| s.is_finite())
        .max_by(f32::total_cmp)?;
    let mut winners = scores.iter().enumerate().filter(|(_, s)| **s == best);
    let (first, _) = winners.next()?;
    if winners.next().is_some() {
        return None;
    }
    u8::try_from(indices[first]).ok()
}

fn serve_ranking(model: &mut SafetensorsReranker, readings: &Readings) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    output.write_all(b"R")?;
    output.flush()?;
    let mut frame = Vec::new();
    let mut len = [0; 2];
    while input.read(&mut len[..1])? != 0 {
        input.read_exact(&mut len[1..])?;
        frame.resize(usize::from(u16::from_le_bytes(len)), 0);
        input.read_exact(&mut frame)?;
        let winner = rank(model, std::str::from_utf8(&frame)?, readings);
        output.write_all(&[winner.unwrap_or(u8::MAX)])?;
        output.flush()?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let assets = args.next().context("缺少模型目录")?;
    let assets = Path::new(&assets);
    let mut model = SafetensorsReranker::load_dir(&assets.join("neural"))?;
    let readings = Readings::load(&assets.join("readings.tsv"))?;
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--rank")) {
        return serve_ranking(&mut model, &readings);
    }
    let mut lex = Lexicon::with_core_grammar();
    lex.mount_compiled_mmap(&assets.join("core.imedict"))?;
    let decoder = LatticeDecoder::new();
    let user = UserStore::new();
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
                && readings.matches(&item.text, &keys)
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
        let forms = Readings::from_text("先\txian\n西\txi\n安\tan\n行\txing hang");
        assert!(forms.matches("西安", "xi'an"));
        assert!(forms.matches("西安", "xian"));
        assert!(forms.matches("行", "hang"));
        assert!(forms.matches("西安", "xi'an'"));
        assert!(!forms.matches("西安", "xi'an''"));
        assert!(!forms.matches("先", "xi'an"));
        assert!(!forms.matches("西安", "xianx"));
        assert!(!forms.matches("新", "xin"));
    }
}
