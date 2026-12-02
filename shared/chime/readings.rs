use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// 万象全拼方案去声调后的单字读音；服务和编号页在同一份表上判断候选资格。
pub struct Readings(HashMap<char, String>);

impl Readings {
    pub fn load(path: &Path) -> std::io::Result<Self> {
        Ok(Self::from_text(&std::fs::read_to_string(path)?))
    }
    pub fn from_text(table: &str) -> Self {
        Self(
            table
                .lines()
                .filter_map(|line| {
                    let (ch, forms) = line.split_once('\t')?;
                    Some((ch.chars().next()?, forms.to_owned()))
                })
                .collect(),
        )
    }
    // 逐字验证万象全拼；用户手打的隔音符必须落在两个字之间。
    pub fn matches(&self, word: &str, keys: &str) -> bool {
        // 末尾单个隔音符表示刚结束的音节，不增加一个待匹配的汉字。
        let keys = keys.strip_suffix('\'').unwrap_or(keys);
        let mut ends = BTreeSet::from([0]);
        for ch in word.chars() {
            let Some(forms) = self.0.get(&ch) else {
                return false;
            };
            let mut next = BTreeSet::new();
            for end in ends {
                let offset = end + usize::from(end > 0 && keys.as_bytes().get(end) == Some(&b'\''));
                for form in forms.split_ascii_whitespace() {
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
}
