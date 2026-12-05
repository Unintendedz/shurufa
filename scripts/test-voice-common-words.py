#!/usr/bin/env python3
"""核对语音热词常用词保护表 common_words.txt 的有序性、内容边界与万象来源署名。"""

from __future__ import annotations

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
COMMON_WORDS = ROOT / "crates/client-providers/src/voice/common_words.txt"
JICHU_DICT = ROOT / "target/rime/template/dicts/jichu.dict.yaml"
NOTICE = ROOT / "resources/licenses/rime-wanxiang-dictionary-NOTICE.txt"
THIRD_PARTY = ROOT / "docs/third-party.md"


def extract_from_jichu(path: Path) -> list[str]:
    words: set[str] = set()
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line or line.startswith("#") or "\t" not in line:
            continue
        parts = line.split("\t")
        if len(parts) < 3:
            continue
        word, _, freq_s = parts[0], parts[1], parts[2]
        try:
            freq = int(freq_s)
        except ValueError:
            continue
        if (
            freq >= 8000
            and 2 <= len(word) <= 4
            and all("\u4e00" <= ch <= "\u9fff" for ch in word)
        ):
            words.add(word)
    return sorted(words, key=lambda item: item.encode("utf-8"))


class VoiceCommonWordsTests(unittest.TestCase):
    def test_table_invariants(self):
        raw = COMMON_WORDS.read_bytes()
        self.assertTrue(raw.endswith(b"\n"))
        self.assertFalse(raw.endswith(b"\n\n"))
        lines = raw.decode("utf-8").splitlines()
        self.assertGreaterEqual(len(lines), 8000)
        self.assertLessEqual(len(lines), 15000)
        # 严格按 UTF-8 字节序升序且无重复，匹配 Rust binary_search(&str) 契约。
        encoded = [word.encode("utf-8") for word in lines]
        self.assertEqual(encoded, sorted(set(encoded)))
        for word in lines:
            self.assertTrue(2 <= len(word) <= 4, word)
            self.assertTrue(all("\u4e00" <= ch <= "\u9fff" for ch in word), word)

        word_set = set(lines)
        for required in ("直接", "问题", "意思", "一直", "结束", "字节"):
            self.assertIn(required, word_set)
        for excluded in ("知界", "名天", "赞散"):
            self.assertNotIn(excluded, word_set)

    def test_license_notices_declare_common_words(self):
        self.assertIn("common_words.txt", NOTICE.read_text(encoding="utf-8"))
        self.assertIn("common_words.txt", THIRD_PARTY.read_text(encoding="utf-8"))

    def test_matches_jichu_dict_when_present(self):
        if not JICHU_DICT.is_file():
            return
        expected = "\n".join(extract_from_jichu(JICHU_DICT)) + "\n"
        self.assertEqual(COMMON_WORDS.read_text(encoding="utf-8"), expected)


if __name__ == "__main__":
    unittest.main()
