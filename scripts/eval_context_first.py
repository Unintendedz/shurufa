#!/usr/bin/env python3
"""量「语境首选」在逐词键入的自然文本上是换对的多还是换错的多。

用例来自 `resources/eval/context-words-ud-v1.tsv`：每个纯汉字词一条，前文是同一句里它前面的原文，键入的是这个词
去声调的拼音。每条比较两种首选：librime 自己的（语境首选关着），和把它前十二条里读音吻合的候选连同前文交给包里的
`ShurufaChime --rank` 之后的。报告首选命中，以及换错（原来对、换了之后错）与换对（原来错、换了之后对）的条数。

候选经 `libmsime_host_api.dylib` 的 C 接口从空的 librime 用户目录读出，只键入不上屏，所以不产生学习。筛候选的规则
与 `crates/host-api/src/rime_typing.rs` 的 `choose_contextual_first` 相同，读音表是包里的 `readings.tsv`。排名直接问
打分进程，不经过按键时的有界等待：量的是打分本身，与机器当时忙不忙无关。

    cargo build --release -p msime-host-api
    python3 scripts/eval_context_first.py run --split test

`build` 子命令从 UD_Chinese-GSDSimp 的 CoNLL-U 文件重新生成评测集。
"""
import argparse
import ctypes
import json
import subprocess
import sys
import tempfile
import time
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
GRAMMAR = Path.home() / 'Library/Application Support/Shurufa/resource-packs/grammar-model-wanxiang/wanxiang-lts-zh-hans.gram'
# 与 `rime_context_rank::DEPTH` 相同：只看 librime 的前十二条。
DEPTH = 12
# 附加行（英文词、Emoji）的身份下标从这里起，见 `rime_typing.rs` 的 `EXTRA_BASE`。
EXTRA_BASE = 1 << 32
MSIME_CANCEL = 3
TONES = {mark: plain for plain, marks in {'a': 'āáǎà', 'e': 'ēéěè', 'i': 'īíǐì', 'o': 'ōóǒò', 'u': 'ūúǔù',
                                         'v': 'ǖǘǚǜü', 'n': 'ńňǹ', 'm': 'ḿ'}.items() for mark in marks}


def is_han(text):
    return bool(text) and all('\u3400' <= ch <= '\u4dbf' or '\u4e00' <= ch <= '\u9fff' for ch in text)


def typed(translit):
    """UD 的带调拼音去掉声调；含字母和隔音符以外的东西时不键入。"""
    keys = ''.join(TONES.get(ch, ch) for ch in unicodedata.normalize('NFC', translit.lower()))
    return keys if keys and all(ch == "'" or 'a' <= ch <= 'z' for ch in keys) else None


def build(args):
    print('# 逐词键入的带上文评测集，取自 UD_Chinese-GSDSimp 的金标准分词与拼音。')
    print(f'# 来源：https://github.com/UniversalDependencies/UD_Chinese-GSDSimp 提交 {args.commit}，CC BY-SA 4.0；')
    print('# 文本出自维基百科，分词与拼音标注来自 Google 通用依存树库及 UD 社区的转换与修订。本文件是它的衍生品，同样按')
    print('# CC BY-SA 4.0 提供。重新生成：python3 scripts/eval_context_first.py build --commit <提交> test=<conllu> dev=<conllu>')
    print('# 列：句子编号 / 各词（空格分隔）/ 各词去声调的拼音（空格分隔；不键入的词写 -）')
    for source in args.sources:
        split, _, path = source.partition('=')
        sentence, name = [], None

        def flush():
            if sentence:
                words, keys = zip(*sentence)
                print(f"{split}-{name}\t{' '.join(words)}\t{' '.join(keys)}")

        for line in Path(path).read_text().splitlines():
            if line.startswith('# sent_id = '):
                name = line.split('= ', 1)[1].removeprefix(f'{split}-')
            elif not line.strip():
                flush()
                sentence = []
            elif not line.startswith('#'):
                columns = line.split('\t')
                if '-' in columns[0] or '.' in columns[0]:
                    continue
                word = columns[1]
                if any(ch.isspace() for ch in word):
                    raise SystemExit(f'{name}: 词里有空白')
                notes = dict(note.split('=', 1) for note in columns[9].split('|') if '=' in note)
                keys = typed(notes.get('Translit', '')) if is_han(word) else None
                sentence.append((word, keys or '-'))
        flush()


def cases(path, split, limit):
    found = []
    for line in Path(path).read_text().splitlines():
        if not line or line.startswith('#'):
            continue
        name, words, keys = line.split('\t')
        if split != 'all' and not name.startswith(split + '-'):
            continue
        left = ''
        for position, (word, key) in enumerate(zip(words.split(' '), keys.split(' ')), 1):
            if key != '-':
                found.append({'id': f'{name}-{position}', 'context': left, 'key': key, 'gold': word})
            left += word
    if limit and limit < len(found):
        # 等距抽样，不取前若干条：前面的句子不代表整份集合。
        found = [found[index * len(found) // limit] for index in range(limit)]
    return found


class Host:
    """`msime_client.h` 里用得到的几个入口。"""

    def __init__(self, library):
        self.library = ctypes.CDLL(str(library))
        self.library.msime_client_string_free.argtypes = [ctypes.c_void_p]
        self.library.msime_client_string_free.restype = None
        text, size, session = ctypes.c_char_p, ctypes.c_size_t, ctypes.c_uint64
        self.prepare = self.bind('msime_client_prepare_host', text, size)
        self.create = self.bind('msime_client_create', text, size)
        self.focus = self.bind('msime_client_focus', session, ctypes.c_bool)
        self.character = self.bind('msime_client_character', session, ctypes.c_uint8, ctypes.c_bool)
        self.punctuation = self.bind('msime_client_punctuation', session, ctypes.c_uint8)
        self.command = self.bind('msime_client_command', session, ctypes.c_uint32)
        self.all_candidates = self.bind('msime_client_all_candidates', session)
        self.destroy = self.bind('msime_client_destroy', session)

    def bind(self, name, *parameters):
        function = getattr(self.library, name)
        function.argtypes, function.restype = parameters, ctypes.c_void_p

        def call(*arguments):
            pointer = function(*arguments)
            try:
                reply = json.loads(ctypes.string_at(pointer))
            finally:
                self.library.msime_client_string_free(pointer)
            if not reply['ok']:
                raise SystemExit(f"{name}: {reply.get('error')}")
            return reply['value']
        return call

    def candidates(self, contents, grammar, keys):
        """各串拼音在空用户目录下 librime 的前 `DEPTH` 条候选。"""
        found = {}
        with tempfile.TemporaryDirectory(prefix='shurufa-context-eval-') as state:
            user = Path(state) / 'rime'
            user.mkdir()
            if grammar.is_file():
                (user / grammar.name).symlink_to(grammar)
            request = json.dumps({'resources': str(contents / 'Resources/EngineResources'), 'state_root': state,
                                  'edition': 'shurufa'}).encode()
            options = self.prepare(request, len(request))
            options.update(edition='shurufa', rime={
                'library': str(contents / 'Frameworks/librime.1.dylib'), 'shared_data': str(contents / 'Resources/Rime'),
                'user_data': str(user), 'log': state, 'schema': 'shurufa', 'context_ranking': False})
            request = json.dumps(options).encode()
            session = self.create(request, len(request))['session']
            self.focus(session, True)
            for key in keys:
                for code in key.encode('ascii'):
                    if code == ord("'"):
                        self.punctuation(session, code)
                    else:
                        self.character(session, code, False)
                rows = [row for row in self.all_candidates(session)['candidates'] if row['id']['index'] < EXTRA_BASE]
                rows.sort(key=lambda row: row['id']['index'])
                found[key] = [row['text'] for row in rows[:DEPTH]]
                self.command(session, MSIME_CANCEL)
            self.destroy(session)
        return found


class Readings:
    """`shared/chime/readings.rs` 的逐字读音匹配。"""

    def __init__(self, path):
        self.forms = {}
        for line in Path(path).read_text().splitlines():
            character, _, forms = line.partition('\t')
            if character:
                self.forms[character[0]] = forms.split()

    def matches(self, word, keys):
        keys = keys.removesuffix("'")
        ends = {0}
        for character in word:
            following = set()
            for end in ends:
                offset = end + (end > 0 and keys[end:end + 1] == "'")
                following.update(offset + len(form) for form in self.forms.get(character, ()) if keys.startswith(form, offset))
            if not following:
                return False
            ends = following
        return len(keys) in ends


class Ranker:
    """`ShurufaChime --rank` 的帧协议：两字节长度、以 NUL 分隔的前文、拼音与候选，回一个字节的下标。"""

    def __init__(self, contents):
        self.process = subprocess.Popen([contents / 'Helpers/ShurufaChime', contents / 'Resources/Chime', '--rank'],
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        if self.process.stdout.read(1) != b'R':
            raise SystemExit('打分进程没有起来')
        self.elapsed = []

    def choose(self, left, key, words):
        packet = '\0'.join([left.replace('\0', ' '), key, *words]).encode()
        started = time.perf_counter()
        self.process.stdin.write(len(packet).to_bytes(2, 'little') + packet)
        self.process.stdin.flush()
        winner = self.process.stdout.read(1)[0]
        self.elapsed.append((time.perf_counter() - started) * 1000)
        return None if winner == 255 else winner

    def close(self):
        self.process.stdin.close()
        self.process.wait()


def run(args):
    contents = args.contents.resolve()
    found = cases(args.set, args.split, args.limit)
    if not found:
        raise SystemExit('没有用例')
    candidates = Host(args.host_api).candidates(contents, args.grammar, sorted({case['key'] for case in found}))
    readings, ranker = Readings(contents / 'Resources/Chime/readings.tsv'), Ranker(contents)
    for case in found:
        head = candidates[case['key']]
        case['off'] = case['on'] = head[0] if head else ''
        eligible = [word for word in head if readings.matches(word, case['key'])]
        # 前文与宿主一样只留末尾 96 个字；没有前文或不足两条候选时不排。
        if case['context'].strip() and len(eligible) >= 2:
            winner = ranker.choose(case['context'][-96:], case['key'], eligible)
            if winner is not None:
                case['on'] = eligible[winner]
    ranker.close()
    hit = lambda arm: sum(case[arm] == case['gold'] for case in found)
    elapsed = sorted(ranker.elapsed) or [0.0]
    print(json.dumps({
        'set': args.set.name, 'split': args.split, 'n': len(found),
        'top1_off': round(hit('off') / len(found), 4), 'top1_on': round(hit('on') / len(found), 4),
        'changed': sum(case['off'] != case['on'] for case in found),
        'changed_wrong': sum(case['off'] == case['gold'] != case['on'] for case in found),
        'changed_right': sum(case['off'] != case['gold'] == case['on'] for case in found),
        'ranked': len(ranker.elapsed), 'rank_ms_median': round(elapsed[len(elapsed) // 2], 2),
        'rank_ms_p95': round(elapsed[len(elapsed) * 95 // 100], 2),
    }, ensure_ascii=False))
    if args.out:
        args.out.write_text(''.join(json.dumps(case, ensure_ascii=False) + '\n' for case in found))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest='command', required=True)
    running = commands.add_parser('run', help='跑评测')
    running.add_argument('--contents', type=Path, default=ROOT / 'target/macos-isolated/Shurufa.app/Contents',
                         help='装好 librime 与 Chime 的应用包的 Contents 目录')
    running.add_argument('--host-api', type=Path, default=ROOT / 'target/macos-cargo/release/libmsime_host_api.dylib')
    running.add_argument('--grammar', type=Path, default=GRAMMAR, help='万象语法模型；文件不存在时不带它')
    running.add_argument('--set', type=Path, default=ROOT / 'resources/eval/context-words-ud-v1.tsv')
    running.add_argument('--split', default='test', help='句子编号的前缀：test、dev，或 all')
    running.add_argument('--limit', type=int, help='等距抽取这么多条')
    running.add_argument('--out', type=Path, help='逐条结果写到这个 jsonl 文件')
    running.set_defaults(handler=run)
    building = commands.add_parser('build', help='从 CoNLL-U 重新生成评测集，写到标准输出')
    building.add_argument('--commit', required=True, help='UD_Chinese-GSDSimp 的提交')
    building.add_argument('sources', nargs='+', metavar='分集=文件')
    building.set_defaults(handler=build)
    args = parser.parse_args()
    args.handler(args)


if __name__ == '__main__':
    sys.exit(main())
