//! 「前文之后的文字以某个候选开头」的对数概率。
//!
//! 模型给的是词元序列的概率，词元由贪心最长匹配切出，常用搭配自成一个词元（「的问题」「没有」）。把前文和候选
//! 各自切开再连乘，问的是「前文最后一个词元到此为止、候选又恰好自成词元」的概率：前文以「的」结尾时「问题」
//! 几乎不会单独出现，「没」也不包含「没有」，越常用的写法越吃亏。这里对拼得出这段文字的词元序列求和：
//! 允许一个词元从前文尾部跨到候选上，候选的最后一个词元可以继续往后延伸。
//! 决策见 `.agents/notes/implemented/bug-fix/2026-12-05-context-first-token-boundaries.md`。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

/// 前文一个词元也切不出来时的起始词元，与官方打分一致。
const BOS: u32 = 0;

/// 贪心切分一次最多看这么多个字，与 `chime_neural::CompactVocab::encode` 一致。
const ENCODE_SPAN: usize = 6;

/// 只看前文末尾这么多个字，与官方打分一致。
const CONTEXT_CHARS: usize = 96;

/// 一串词元之后下一个词元的对数概率，下标是词元编号。
pub trait NextTokens {
    /// 算不出来时为 `None`，整次打分随之作废。
    fn after(&mut self, tokens: &[u32]) -> Option<Rc<[f32]>>;
}

/// 模型的词元表。
pub struct Pieces {
    ids: HashMap<String, u32>,
    /// 含汉字的词元的每个开头 → 以它开头的全部词元（含它自己）。
    starting: HashMap<String, Vec<u32>>,
    /// 后面紧跟一个汉字还能凑成更长词元的开头：前文以它结尾时，切分要看接下来的字。
    crossable: HashSet<String>,
    /// 最长的含汉字词元有几个字。
    longest: usize,
}

/// 一条走到一半的词元序列：已经走到 `node`，这一段的对数概率是 `walked`，还要拼出 `text`；
/// 下一个词元必须越过字节位置 `floor`（它前面那段是前文，只能由跨过前文末尾的词元带上）。
struct Trail {
    word: usize,
    node: Vec<u32>,
    text: String,
    floor: usize,
    walked: f64,
}

/// 各候选已经算准的部分，和还没走完的序列。没走完的序列至多再贡献它走到这一步的概率。
struct Tally {
    settled: Vec<Vec<f64>>,
    pending: Vec<Trail>,
}

impl Tally {
    /// 候选的概率至少有这么多。
    fn low(&self, word: usize) -> f64 {
        log_sum(&self.settled[word])
    }

    /// 候选的概率至多有这么多。
    fn high(&self, word: usize) -> f64 {
        let open = self.pending.iter().filter(|trail| trail.word == word);
        let terms: Vec<f64> = open
            .map(|trail| trail.walked)
            .chain(self.settled[word].iter().copied())
            .collect();
        log_sum(&terms)
    }
}

fn is_han(ch: char) -> bool {
    matches!(ch, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

fn log_sum(terms: &[f64]) -> f64 {
    let top = terms.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if top == f64::NEG_INFINITY {
        return top;
    }
    top + terms
        .iter()
        .map(|term| (term - top).exp())
        .sum::<f64>()
        .ln()
}

impl Pieces {
    pub fn load(path: &Path) -> std::io::Result<Self> {
        Ok(Self::from_text(&std::fs::read_to_string(path)?))
    }

    /// 每行是 `编号<TAB>词元`。
    pub fn from_text(table: &str) -> Self {
        let ids: HashMap<String, u32> = table
            .lines()
            .filter_map(|line| {
                let (id, piece) = line.split_once('\t')?;
                Some((piece.to_owned(), id.parse().ok()?))
            })
            .collect();
        let mut starting: HashMap<String, Vec<u32>> = HashMap::new();
        let mut crossable = HashSet::new();
        let mut longest = 0;
        for (piece, &id) in &ids {
            if !piece.chars().any(is_han) {
                continue;
            }
            longest = longest.max(piece.chars().count());
            let mut rest = piece.chars();
            while rest.next().is_some() {
                let head = &piece[..piece.len() - rest.as_str().len()];
                starting.entry(head.to_owned()).or_default().push(id);
                if rest.clone().next().is_some_and(is_han) {
                    crossable.insert(head.to_owned());
                }
            }
        }
        Self {
            ids,
            starting,
            crossable,
            longest,
        }
    }

    /// 词元编号是否都落在大小为 `size` 的词表里。
    pub fn fits(&self, size: usize) -> bool {
        self.ids.values().all(|&id| (id as usize) < size)
    }

    /// 与官方 `encode` 相同的贪心最长匹配，另记下每个词元在原文里的字节区间。空白跳过，词表外的字不产生词元。
    fn encode(&self, text: &str) -> (Vec<u32>, Vec<(usize, usize)>) {
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let (mut ids, mut spans) = (Vec::new(), Vec::new());
        let mut at = 0;
        while at < chars.len() {
            let start = chars[at].0;
            let found = (!chars[at].1.is_whitespace())
                .then(|| {
                    (1..=(chars.len() - at).min(ENCODE_SPAN))
                        .rev()
                        .find_map(|span| {
                            let end = chars.get(at + span).map_or(text.len(), |next| next.0);
                            Some((*self.ids.get(&text[start..end])?, span, end))
                        })
                })
                .flatten();
            match found {
                Some((id, span, end)) => {
                    ids.push(id);
                    spans.push((start, end));
                    at += span;
                }
                None => at += 1,
            }
        }
        (ids, spans)
    }

    /// 把第 `at` 条没走完的序列往下走一个词元：以剩下的文字开头的词元（可以超出它）到此算准，
    /// 只盖住剩下文字开头一段的词元各自成为一条新的没走完的序列。
    fn step(&self, lm: &mut impl NextTokens, tally: &mut Tally, at: usize) -> Option<()> {
        let trail = tally.pending.swap_remove(at);
        let next = lm.after(&trail.node)?;
        let ends: Vec<f64> = self
            .starting
            .get(&trail.text)
            .into_iter()
            .flatten()
            .map(|&id| f64::from(next[id as usize]))
            .collect();
        tally.settled[trail.word].push(trail.walked + log_sum(&ends));
        for (cut, _) in trail
            .text
            .char_indices()
            .filter(|&(cut, _)| cut > trail.floor)
        {
            if let Some(&id) = self.ids.get(&trail.text[..cut]) {
                let mut node = trail.node.clone();
                node.push(id);
                tally.pending.push(Trail {
                    word: trail.word,
                    node,
                    text: trail.text[cut..].to_owned(),
                    floor: 0,
                    walked: trail.walked + f64::from(next[id as usize]),
                });
            }
        }
        Some(())
    }

    /// 词表里有没有一串词元能从越过 `floor` 的地方起拼出 `text`（最后一个可以超出它）。
    fn spells(&self, text: &str, floor: usize) -> bool {
        self.starting.contains_key(text)
            || text.char_indices().any(|(cut, _)| {
                cut > floor && self.ids.contains_key(&text[..cut]) && self.spells(&text[cut..], 0)
            })
    }

    /// 每个候选要求和的词元序列的起点，有两类。一类是前文照官方切分原样不动，候选另起词元。另一类里有一个
    /// 词元跨过前文末尾：它从前文尾部某个字开始，盖住前文剩下的字和候选开头的至少一个字，它之前的文字照
    /// 官方切分重切。模型算不出来时为 `None`。
    fn open(&self, lm: &mut impl NextTokens, context: &str, words: &[&str]) -> Option<Tally> {
        let context = context.trim();
        let skip = context.chars().count().saturating_sub(CONTEXT_CHARS);
        let tail = &context[context
            .char_indices()
            .nth(skip)
            .map_or(context.len(), |c| c.0)..];
        // 官方打分总是从句号起头，这样有没有前文都落在同一套位置上。
        let text = if tail.starts_with('。') {
            tail.to_owned()
        } else {
            format!("。{tail}")
        };
        let (ids, spans) = self.encode(&text);
        // 前文末尾连成一串的词元从哪里开始；空白和词表外的字把它断开，词元跨不过去。
        let mut run = text.len();
        for &(start, end) in spans.iter().rev() {
            if end != run {
                break;
            }
            run = start;
        }
        // 跨过前文末尾的词元可以从哪些字开始，由近及远。
        let opens: Vec<usize> = text
            .char_indices()
            .rev()
            .take(self.longest.saturating_sub(1))
            .map(|(at, _)| at)
            .take_while(|&at| at >= run)
            .filter(|&at| self.crossable.contains(&text[at..]))
            .collect();
        // 最早的起点落在哪个词元里；它前面的词元在每条序列里都一样。
        let stable = opens.last().map_or(ids.len(), |&earliest| {
            spans.partition_point(|span| span.1 <= earliest)
        });
        // 前面一个词元也没有时从起始词元算起，与官方打分一致。
        let head = match stable {
            0 => vec![BOS],
            _ => ids[..stable].to_vec(),
        };
        let mut tally = Tally {
            settled: vec![Vec::new(); words.len()],
            pending: Vec::new(),
        };
        // 从 `head` 沿 `tokens` 走到头，各候选从那里起还要拼出 `rest` 加上自己。
        let mut start = |tokens: &[u32], rest: &str| {
            let mut node = head.clone();
            let mut walked = 0.0;
            for &id in tokens {
                walked += f64::from(lm.after(&node)?[id as usize]);
                node.push(id);
            }
            for (word, written) in words.iter().enumerate() {
                tally.pending.push(Trail {
                    word,
                    node: node.clone(),
                    text: format!("{rest}{written}"),
                    floor: rest.len(),
                    walked,
                });
            }
            Some(())
        };
        for &at in &opens {
            start(&self.encode(&text[spans[stable].0..at]).0, &text[at..])?;
        }
        start(&ids[stable..], "")?;
        Some(tally)
    }

    /// 各候选的对数概率，相差一个与候选无关的常数；词表拼不出来的候选是负无穷。模型算不出来时为 `None`。
    /// 把每条序列都走到头，只用来核对 [`Pieces::choose`]。
    #[cfg(test)]
    fn scores(&self, lm: &mut impl NextTokens, context: &str, words: &[&str]) -> Option<Vec<f64>> {
        let mut tally = self.open(lm, context, words)?;
        while !tally.pending.is_empty() {
            self.step(lm, &mut tally, 0)?;
        }
        Some((0..words.len()).map(|word| tally.low(word)).collect())
    }

    /// 该排在第一位的候选的下标；0 是原来的首选，表示不换。
    ///
    /// 只有某个候选的对数概率比原首选高出 `margin` 以上才换，换成其中概率唯一最高的那个。原首选词表拼不出来、
    /// 最高的不止一个，或排在获选候选前面的候选有一条拼不出来时，没有依据作判断，为 `None`；模型算不出来
    /// 时也是 `None`。
    ///
    /// 不必把每条序列都走到头：谁也不可能比原首选高出门槛，或领先者已经算准的部分超过其余每个候选至多
    /// 能到的值时就定了。分不出来时，把仍可能改变结果的序列里概率最大的一条往下走一个词元。
    pub fn choose(
        &self,
        lm: &mut impl NextTokens,
        context: &str,
        words: &[&str],
        margin: f64,
    ) -> Option<usize> {
        let mut tally = self.open(lm, context, words)?;
        let mut spelled = vec![false; words.len()];
        for trail in &tally.pending {
            spelled[trail.word] |= self.spells(&trail.text, trail.floor);
        }
        if !*spelled.first()? {
            return None;
        }
        loop {
            let lows: Vec<f64> = (0..words.len()).map(|word| tally.low(word)).collect();
            let highs: Vec<f64> = (0..words.len()).map(|word| tally.high(word)).collect();
            // 还可能比原首选高出门槛的候选。
            let challengers: Vec<usize> = (1..words.len())
                .filter(|&word| highs[word] - lows[0] > margin)
                .collect();
            if challengers.is_empty() {
                return Some(0);
            }
            let lead = *challengers
                .iter()
                .max_by(|a, b| lows[**a].total_cmp(&lows[**b]))?;
            let caught = |word: &usize| *word != lead && highs[*word] >= lows[lead];
            if lows[lead] - highs[0] > margin && !challengers.iter().any(caught) {
                return spelled[..lead].iter().all(|ok| *ok).then_some(lead);
            }
            let undecided = |trail: &&Trail| trail.word == 0 || challengers.contains(&trail.word);
            let (at, _) = tally
                .pending
                .iter()
                .enumerate()
                .filter(|(_, trail)| undecided(trail))
                .max_by(|a, b| a.1.walked.total_cmp(&b.1.walked))?;
            self.step(lm, &mut tally, at)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 由一批带概率的整段文字导出的词元模型：每段按同一套贪心切分，条件概率就是这批文字里的频率。
    struct Corpus {
        after: HashMap<Vec<u32>, Rc<[f32]>>,
        size: usize,
        /// 被问过分布的词元序列。
        asked: HashSet<Vec<u32>>,
    }

    impl Corpus {
        fn new(pieces: &Pieces, texts: &[(&str, f64)]) -> Self {
            let size = pieces.ids.values().max().map_or(0, |id| *id as usize + 1);
            let mut mass: HashMap<Vec<u32>, Vec<f64>> = HashMap::new();
            for (text, weight) in texts {
                // 带空格的是直接给出的词元序列，用来表示模型习惯的切法与官方切分不同的文字。
                let ids: Vec<u32> = match text.contains(' ') {
                    true => text.split(' ').map(|piece| pieces.ids[piece]).collect(),
                    false => pieces.encode(text).0,
                };
                for at in 0..ids.len() {
                    mass.entry(ids[..at].to_vec())
                        .or_insert_with(|| vec![0.0; size])[ids[at] as usize] += weight;
                }
            }
            let after = mass
                .into_iter()
                .map(|(node, mass)| {
                    let total: f64 = mass.iter().sum();
                    let row: Vec<f32> = mass.iter().map(|m| (m / total).ln() as f32).collect();
                    (node, row.into())
                })
                .collect();
            Self {
                after,
                size,
                asked: HashSet::new(),
            }
        }
    }

    impl NextTokens for Corpus {
        fn after(&mut self, tokens: &[u32]) -> Option<Rc<[f32]>> {
            self.asked.insert(tokens.to_vec());
            let unseen = || vec![f32::NEG_INFINITY; self.size].into();
            Some(self.after.get(tokens).cloned().unwrap_or_else(unseen))
        }
    }

    /// 词元按空格分开，编号就是次序。
    fn table(pieces: &str) -> Pieces {
        let rows: Vec<String> = pieces
            .split(' ')
            .enumerate()
            .map(|(id, piece)| format!("{id}\t{piece}"))
            .collect();
        Pieces::from_text(&rows.join("\n"))
    }

    /// 这批文字里，前文之后以各候选开头的那些文字的概率之比。
    fn truth(texts: &[(&str, f64)], context: &str, words: &[&str]) -> Vec<f64> {
        words
            .iter()
            .map(|word| {
                let lead = format!("。{context}{word}");
                texts
                    .iter()
                    .filter(|(text, _)| text.replace(' ', "").starts_with(&lead))
                    .map(|(_, weight)| weight)
                    .sum::<f64>()
                    .ln()
            })
            .collect()
    }

    fn assert_matches_truth(pieces: &Pieces, texts: &[(&str, f64)], context: &str, words: &[&str]) {
        let mut lm = Corpus::new(pieces, texts);
        let scores = pieces.scores(&mut lm, context, words).unwrap();
        let truth = truth(texts, context, words);
        // 只走到分出高下为止，选出来的也是整段文字里概率最高的那个候选。
        let likeliest = (0..words.len()).max_by(|a, b| truth[*a].total_cmp(&truth[*b]));
        let chosen = pieces.choose(&mut Corpus::new(pieces, texts), context, words, 0.0);
        assert_eq!(chosen, likeliest, "{context} {words:?}");
        for (pair, expected) in scores.windows(2).zip(truth.windows(2)) {
            let (got, want) = (pair[0] - pair[1], expected[0] - expected[1]);
            assert!(
                (got - want).abs() < 1e-4,
                "{context} {words:?}: {scores:?} 对 {truth:?}"
            );
        }
    }

    const PIECES: &str = concat!(
        "<bos> <unk> 。 甲 的 问 题 问题 的问题 文 体 文体 没 没有 煤 用 了 打 出 打出 来 出来 答 ",
        "丙 丁 丙丁戊 戊 己 子 这是 这是我 我 我的 书 得 走"
    );

    #[test]
    fn a_word_merged_with_the_end_of_the_context_keeps_its_probability() {
        let pieces = table(PIECES);
        let texts = [
            ("。甲的问题了", 0.6),
            ("。甲的文体了", 0.1),
            ("。甲的用了", 0.3),
        ];
        assert_matches_truth(&pieces, &texts, "甲的", &["问题", "文体"]);
        let mut lm = Corpus::new(&pieces, &texts);
        let scores = pieces.scores(&mut lm, "甲的", &["问题", "文体"]).unwrap();
        assert!(scores[0] > scores[1]);
        // 分开切分时「的」之后从不单独出现「问题」。
        let (context, _) = pieces.encode("。甲的");
        let alone = lm.after(&context).unwrap()[pieces.ids["问题"] as usize];
        assert_eq!(alone, f32::NEG_INFINITY);
    }

    #[test]
    fn longer_tokens_that_start_with_the_word_count_towards_it() {
        let pieces = table(PIECES);
        let texts = [("。甲没有了", 0.5), ("。甲没用了", 0.1), ("。甲煤了", 0.4)];
        assert_matches_truth(&pieces, &texts, "甲", &["没", "煤"]);
        let texts = [
            ("。甲打出来了", 0.3),
            ("。甲打出了", 0.2),
            ("。甲答出了", 0.4),
            ("。甲答题", 0.1),
        ];
        assert_matches_truth(&pieces, &texts, "甲", &["打出", "答出"]);
    }

    #[test]
    fn an_earlier_boundary_is_reopened_when_a_token_can_span_it() {
        let pieces = table(PIECES);
        // 「丙丁」不是词元而「丙丁戊」是：前文切成「丙」「丁」，接上「戊」之后整段并成一个词元。
        let texts = [("。丙丁戊了", 0.7), ("。丙丁己了", 0.2), ("。丙丁子", 0.1)];
        assert_eq!(pieces.encode("。丙丁").0.len(), 3);
        assert_matches_truth(&pieces, &texts, "丙丁", &["戊", "己", "子"]);
    }

    #[test]
    fn a_token_may_start_inside_the_last_token_of_the_context() {
        let pieces = table(PIECES);
        // 官方切分把前文并成「这是我」，模型见惯的却是「这是」「我的」。
        let texts = [("。 这是 我的 书", 0.9), ("。 这是我 得 走", 0.1)];
        assert_eq!(pieces.encode("。这是我").0.len(), 2);
        assert_matches_truth(&pieces, &texts, "这是我", &["的", "得"]);
    }

    #[test]
    fn a_word_the_vocabulary_cannot_spell_scores_negative_infinity() {
        let pieces = table(PIECES);
        let texts = [("。甲的问题了", 1.0)];
        let mut lm = Corpus::new(&pieces, &texts);
        let scores = pieces.scores(&mut lm, "甲的", &["问题", "闻题"]).unwrap();
        assert!(scores[0].is_finite());
        assert_eq!(scores[1], f64::NEG_INFINITY);
    }

    #[test]
    fn keeps_the_first_word_unless_another_is_likelier_by_the_margin() {
        let pieces = table(PIECES);
        let texts = [("。甲没了", 0.3), ("。甲煤了", 0.6), ("。甲用了", 0.1)];
        let mut lm = Corpus::new(&pieces, &texts);
        // 「煤」的概率是「没」的两倍，对数概率差约 0.69。
        assert_eq!(pieces.choose(&mut lm, "甲", &["没", "煤"], 0.5), Some(1));
        assert_eq!(pieces.choose(&mut lm, "甲", &["没", "煤"], 0.7), Some(0));
        assert_eq!(pieces.choose(&mut lm, "甲", &["煤", "没"], 0.0), Some(0));
        // 一样可能时不换。
        let texts = [("。甲没了", 0.5), ("。甲煤了", 0.5)];
        let mut lm = Corpus::new(&pieces, &texts);
        assert_eq!(pieces.choose(&mut lm, "甲", &["没", "煤"], 0.0), Some(0));
    }

    #[test]
    fn chooses_nothing_between_two_equally_likely_challengers() {
        let pieces = table(PIECES);
        let texts = [("。甲没了", 0.1), ("。甲煤了", 0.45), ("。甲用了", 0.45)];
        let mut lm = Corpus::new(&pieces, &texts);
        assert_eq!(pieces.choose(&mut lm, "甲", &["没", "煤", "用"], 0.0), None);
    }

    #[test]
    fn chooses_nothing_past_a_word_the_vocabulary_cannot_spell() {
        let pieces = table(PIECES);
        let texts = [("。甲的问题了", 0.9), ("。甲的文体了", 0.1)];
        let mut lm = Corpus::new(&pieces, &texts);
        assert_eq!(pieces.choose(&mut lm, "甲的", &["闻题", "问题"], 0.0), None);
        assert_eq!(
            pieces.choose(&mut lm, "甲的", &["文体", "闻题", "问题"], 0.0),
            None
        );
        assert_eq!(
            pieces.choose(&mut lm, "甲的", &["文体", "问题", "闻题"], 0.0),
            Some(1)
        );
        assert_eq!(
            pieces.choose(&mut lm, "甲的", &["问题", "闻题"], 0.0),
            Some(0)
        );
    }

    #[test]
    fn stops_walking_once_the_leader_cannot_be_caught() {
        let pieces = table(PIECES);
        let texts = [("。甲打出了", 0.9), ("。甲答出了", 0.1)];
        let after_da = pieces.encode("。甲答").0;
        let mut lm = Corpus::new(&pieces, &texts);
        assert_eq!(
            pieces.choose(&mut lm, "甲", &["答出", "打出"], 0.0),
            Some(1)
        );
        // 「答」这个词元的概率已经低于「打出」算准的部分，它后面是什么不用再问模型。
        assert!(!lm.asked.contains(&after_da));
        pieces.scores(&mut lm, "甲", &["答出", "打出"]).unwrap();
        assert!(lm.asked.contains(&after_da));
    }

    #[test]
    fn splits_text_exactly_like_the_official_tokenizer() {
        let tokens: Vec<String> = PIECES.split(' ').map(str::to_owned).collect();
        let official = chime_neural::CompactVocab::from_tokens(&tokens);
        let pieces = table(PIECES);
        for text in [
            "。甲的问题了",
            "。甲 没有\n打出来",
            "。丙丁戊己庚",
            "。乙甲的文体",
            "",
        ] {
            let mut expected = official.encode(text, false);
            expected.retain(|&id| id != 1);
            assert_eq!(pieces.encode(text).0, expected, "{text}");
        }
    }

    #[test]
    fn an_empty_context_starts_from_the_anchor() {
        let pieces = table(PIECES);
        let texts = [("。没有了", 0.8), ("。煤了", 0.2)];
        assert_matches_truth(&pieces, &texts, "", &["没", "煤"]);
    }
}
