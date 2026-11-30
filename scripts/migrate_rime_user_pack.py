#!/usr/bin/env python3
"""把原有内核里批量导入的词迁成 librime 的静态词库包 `shurufa_user.dict.yaml`。

来源是原用户词库 `msime_user.db` 的 `user_dictionary_operations`：拼音词库里用户新增（`user_inserted=1`）的词条。
只取「批量导入」的那些——按写入时间的分钟聚簇，一分钟内写入不少于 `--batch-minimum` 条的分钟算一个批次；
逐条写入的是原内核自己学到或造出的词，不迁。万象词库已有的词也不迁。

librime 的词库包只能使用主词库已有的音节，而万象的音节带声调、原词库的拼音不带。这里按「字 → 万象单字表里的
带调读音」逐字对回：一个字的各个读音里，去掉声调后与原拼音相同的取词频最高的那个；有任何一个字对不上的词跳过。
词条权重一律写 1：同码有万象词时排在它们后面，没有时就是它。

只打印条数，不打印词条。输出写到 librime 的用户目录，输入法下次启动时编译生效。
"""
import argparse
import collections
import sqlite3
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
STATE = Path.home() / "Library/Application Support/Shurufa"
# 与 resources/rime/shurufa.schema.yaml 的 speller/algebra 里去声调那一条 xlit 相同。
TONED = "āáǎàēéěèīíǐìōóǒòūúǔùüǖǘǚǜńňǹḿ"
PLAIN = "aaaaeeeeiiiioooouuuuvvvvvnnnm"
STRIP = str.maketrans(TONED, PLAIN, "\u0304\u0300")
# 方案把这三个无韵母音节改写成能键入的形式。
VOWELLESS = {"ng": "eng", "n": "en", "m": "me"}
# 不参与对照的万象词库文件：英文、混合编码与简码表。
OTHER_TABLES = {"en.dict.yaml", "mixed.dict.yaml", "abbrev.dict.yaml", "t9_abbrev.dict.yaml"}


def typed_forms(toned: str) -> set[str]:
    """一个带调音节按方案的拼写运算可以键入的不带调拼写（不含简拼）。"""
    plain = toned.translate(STRIP)
    plain = VOWELLESS.get(plain, plain)
    forms = {plain}
    if plain in ("nve", "lve"):
        forms.add(plain[0] + "ue")
    if len(plain) == 2 and plain[0] in "jqxy" and plain[1] in "uv":
        forms.add(plain[0] + ("v" if plain[1] == "u" else "u"))
    return forms


def wanxiang_entries(dictionary: Path):
    """万象词库各表的 (词, 带调拼音, 词频)。"""
    for table in sorted((dictionary / "dicts").glob("*.dict.yaml")):
        if table.name in OTHER_TABLES:
            continue
        body = False
        for line in table.open(encoding="utf-8"):
            if not body:
                body = line.strip() == "..."
                continue
            fields = line.rstrip("\n").split("\t")
            if len(fields) >= 2 and fields[0] and not fields[0].startswith("#"):
                weight = int(fields[2]) if len(fields) > 2 and fields[2].isdigit() else 0
                yield fields[0], fields[1], weight


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--database", type=Path, default=STATE / "user/msime_user.db")
    parser.add_argument("--dictionary", type=Path, default=ROOT / "target/rime/template")
    parser.add_argument("--out", type=Path, default=STATE / "rime/shurufa_user.dict.yaml")
    parser.add_argument("--batch-minimum", type=int, default=200)
    parser.add_argument("--eval-set", type=Path, help="另写一份评测集（id、输入、期望、音节数），用 eval 示例核对迁移结果")
    arguments = parser.parse_args()

    known: set[str] = set()
    readings: dict[str, dict[str, tuple[int, str]]] = collections.defaultdict(dict)
    for word, code, weight in wanxiang_entries(arguments.dictionary):
        known.add(word)
        if len(word) == 1 and " " not in code:
            for form in typed_forms(code):
                if weight >= readings[word].get(form, (-1, ""))[0]:
                    readings[word][form] = (weight, code)
    if not known:
        raise SystemExit(f"no dictionary tables under {arguments.dictionary}; run scripts/prepare_rime.py first")

    connection = sqlite3.connect(f"file:{arguments.database}?mode=ro", uri=True)
    rows = connection.execute(
        "SELECT key, value, updated_at FROM user_dictionary_operations"
        " WHERE operation = 'upsert' AND dictionary = 'pinyin' AND user_inserted = 1"
    ).fetchall()
    per_minute = collections.Counter(updated // 60 for _, _, updated in rows)
    batches = {minute for minute, count in per_minute.items() if count >= arguments.batch_minimum}
    imported = [(key, word) for key, word, updated in rows if updated // 60 in batches]

    entries: dict[tuple[str, str], str] = {}
    skipped = collections.Counter()
    for key, word in imported:
        if word in known:
            skipped["万象已有"] += 1
            continue
        syllables = key.split("'")
        if len(syllables) != len(word):
            skipped["拼音与字数对不上"] += 1
            continue
        toned = [readings.get(character, {}).get(syllable) for character, syllable in zip(word, syllables)]
        if not all(toned):
            skipped["有字的读音对不上"] += 1
            continue
        entries[(word, " ".join(code for _, code in toned))] = "".join(syllables)

    arguments.out.parent.mkdir(parents=True, exist_ok=True)
    with arguments.out.open("w", encoding="utf-8") as pack:
        pack.write("# 由 scripts/migrate_rime_user_pack.py 从原用户词库的批量导入词生成；可以手工增删，改后重启输入法生效。\n")
        pack.write('---\nname: shurufa_user\nversion: "1"\nsort: by_weight\n...\n')
        for word, code in sorted(entries):
            pack.write(f"{word}\t{code}\t1\n")
    if arguments.eval_set:
        arguments.eval_set.parent.mkdir(parents=True, exist_ok=True)
        with arguments.eval_set.open("w", encoding="utf-8") as cases:
            for number, ((word, _), typed) in enumerate(sorted(entries.items())):
                cases.write(f"m-{number}\t{typed}\t{word}\t{len(word)}\n")
    print(f"批量导入批次 {len(batches)} 个，共 {len(imported)} 条", file=sys.stderr)
    for reason, count in sorted(skipped.items()):
        print(f"  跳过（{reason}）：{count}", file=sys.stderr)
    print(f"写入 {len(entries)} 条 -> {arguments.out}", file=sys.stderr)


if __name__ == "__main__":
    main()
