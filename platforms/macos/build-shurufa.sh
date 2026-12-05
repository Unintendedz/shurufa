#!/usr/bin/env bash
# 构建 arm64 原生独立版 Shurufa.app（不依赖 Tauri、旧 safetensors 模型或笔画/辅助码包），并装入 librime 路径的载荷。
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"
export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk
[[ -d "$SDKROOT" ]] || { echo "需要 Command Line Tools 的 MacOSX26.5.sdk" >&2; exit 1; }
export CARGO_TARGET_DIR="$root/target/macos-cargo"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-6}"
export CFLAGS=-mmacosx-version-min=13.0
export CXXFLAGS=-mmacosx-version-min=13.0
export CMAKE_OSX_DEPLOYMENT_TARGET=13.0
export CMAKE_PREFIX_PATH="$(brew --prefix)"

# 在构建之前校验签名 entitlements，拒绝包含受限键（com.apple.developer.*）的描述文件，以免包编完后被 AMFI 静默拒载。
entitlements="${MSIME_VOICE_ENTITLEMENTS:-$root/platforms/macos/resources/VoiceInput.entitlements}"
[[ -f "$entitlements" ]] || { echo "缺少签名描述文件: $entitlements" >&2; exit 1; }
if /usr/bin/plutil -convert json -o - "$entitlements" | python3 -c '
import json, sys
data = json.load(sys.stdin)
restricted = sorted(k for k in data if k.startswith("com.apple.developer."))
if restricted:
    sys.stderr.write("restricted entitlements rejected: " + ", ".join(restricted) + "\n")
    sys.exit(1)
'; then :; else
  exit 1
fi

cargo build --release -p msime-host-api --locked
python3 scripts/fetch_stroke_dictionary.py
resources="$(cargo run --quiet -p msime-client-core --example install_resources --locked -- target/resources)"
cargo run --quiet --release -p msime-engine --example build_lexicon_calibration --locked -- \
  --pinyin-db "$resources/msime-pinyin.db" \
  --output "$root/target/language-dictionaries/shurufa-lexicon-calibration.bin" >/dev/null
MSIME_EDITION=shurufa bash platforms/macos/stage-resources.sh "$resources"

revision="$(git rev-parse HEAD)"
if [[ -n "$(git status --porcelain)" ]]; then
  echo "工作区有未提交的改动，bundle 不写源码修订" >&2
  revision=""
fi
bundle="$root/target/macos-isolated/Shurufa.app"
# 清空旧 bundle 目录再配置与装配，避免已删除的资源残留，同时让 CMake configure 重新生成 Info.plist。
rm -rf "$bundle"
cmake -G Ninja -S platforms/macos -B target/macos-isolated \
  -DCMAKE_BUILD_TYPE=Release \
  -DMSIME_EDITION=shurufa \
  -DMSIME_INPUT_SOURCE_REVISION="$revision" \
  -DMSIME_HOST_LIBRARY="$CARGO_TARGET_DIR/release/libmsime_host_api.a" \
  -DCMAKE_OSX_ARCHITECTURES=arm64 -DCMAKE_OSX_DEPLOYMENT_TARGET=13.0 \
  -DCMAKE_OSX_SYSROOT="$SDKROOT" -DCMAKE_PREFIX_PATH="$CMAKE_PREFIX_PATH" \
  -DPython3_EXECUTABLE="$(brew --prefix python@3.14)/bin/python3.14"
cmake --build target/macos-isolated --target MSIMEClientInputMethod --parallel "$CARGO_BUILD_JOBS"

# librime 路径的载荷（默认不启用，见 README「librime 内核」）：动态库与语法模型插件进 Frameworks，
# 方案、词库与预编译结果进 Resources/Rime。librime 在自己旁边的 rime-plugins/ 里找插件；
# 语法模型是按需下载的资源包，不随包。
python3 scripts/prepare_rime.py >/dev/null
rime="$root/target/rime"
mkdir -p "$bundle/Contents/Frameworks/rime-plugins"
lipo "$rime/librime/dist/lib/librime.1.dylib" -thin arm64 -output "$bundle/Contents/Frameworks/librime.1.dylib"
lipo "$rime/librime/dist/lib/rime-plugins/librime-octagram.dylib" -thin arm64 \
  -output "$bundle/Contents/Frameworks/rime-plugins/librime-octagram.dylib"
rsync -a --delete --exclude '*.gram' "$rime/template/" "$bundle/Contents/Resources/Rime/"

# Chime 使用与权重配套的拼音索引和 Metal 运行库，键入时只访问包内资源。
"$(brew --prefix python@3.14)/bin/python3.14" scripts/prepare_chime.py "$bundle/Contents"

signing_name="${SHURUFA_SIGNING_NAME:-Shurufa Local Signing}"
find_identity() { security find-certificate -c "$signing_name" -Z 2>/dev/null | awk '/^SHA-1 hash:/{print $3; exit}'; }
identity="$(find_identity)"
if [[ -z "$identity" ]]; then
  SHURUFA_SIGNING_NAME="$signing_name" bash platforms/macos/scripts/create-shurufa-signing-identity.sh || true
  identity="$(find_identity)"
fi
if [[ -z "$identity" ]]; then
  echo "没能在钥匙串里建「$signing_name」，按 ad-hoc 签名" >&2
  identity=-
fi

if [[ -f "$bundle/Contents/Frameworks/libshurufa_neural.dylib" ]]; then
  codesign --force --sign "$identity" "$bundle/Contents/Frameworks/libshurufa_neural.dylib"
fi
if [[ -f "$bundle/Contents/Helpers/ShurufaNeuralService" ]]; then
  codesign --force --sign "$identity" "$bundle/Contents/Helpers/ShurufaNeuralService"
fi
codesign --force --sign "$identity" "$bundle/Contents/Frameworks/rime-plugins/librime-octagram.dylib"
codesign --force --sign "$identity" "$bundle/Contents/Frameworks/librime.1.dylib"
codesign --force --sign "$identity" "$bundle/Contents/Frameworks/libjaccl.dylib"
codesign --force --sign "$identity" "$bundle/Contents/Frameworks/libmlx.dylib"
codesign --force --sign "$identity" "$bundle/Contents/Helpers/ShurufaChime"
codesign --force --deep --sign "$identity" --entitlements "$entitlements" "$bundle"
codesign --verify --deep --strict "$bundle"

# 装包检查：用包里签好名的 librime 与只读数据、空的用户目录键入冒烟用例，要求首选全部命中。
# 语法模型那一组答对，说明包里的插件已装载并读到了模型；本机没装语法模型时跳过。
rime_check() {
  local log="$root/target/rime/bundle-check.log"
  if ! cargo run --quiet --release -p shurufa-rime-core --example eval --locked -- \
    --library "$bundle/Contents/Frameworks/librime.1.dylib" --shared "$bundle/Contents/Resources/Rime" \
    --empty-user --require-top1 "$@" >"$log" 2>&1; then
    cat "$log" >&2
    echo "librime 装包检查失败" >&2
    exit 1
  fi
}
rime_check --set resources/eval/rime-smoke-v1.tsv
"$(brew --prefix python@3.14)/bin/python3.14" - "$bundle/Contents" <<'PY'
import pathlib, platform, subprocess, sys
if int(platform.mac_ver()[0].split('.')[0]) < 14:
    print('skipped: Chime 整句服务需要 macOS 14 或以上')
    sys.exit(0)
contents = pathlib.Path(sys.argv[1])
result = subprocess.run([contents/'Helpers/ShurufaChime', contents/'Resources/Chime'],
                        input='dangqianma\n', text=True, capture_output=True, check=True, timeout=60)
if result.stdout.splitlines() != ['当前吗']:
    raise SystemExit('Chime 装包检查失败，真实模型没有返回预期整句')
# 语境首选：每条用例的前文、拼音和候选交给排名服务，排完之后的首选要与期望一致。
rows = [line.split('\t') for line in pathlib.Path('resources/eval/context-rank-v1.tsv').read_text().splitlines()
        if line and not line.startswith('#')]
frames = b''
for _, left, keys, words, _ in rows:
    packet = '\0'.join([left, keys, *words.split(' ')]).encode()
    frames += len(packet).to_bytes(2, 'little') + packet
rank = subprocess.run([contents/'Helpers/ShurufaChime', contents/'Resources/Chime', '--rank'],
                      input=frames, capture_output=True, check=True, timeout=60)
if rank.stdout[:1] != b'R' or len(rank.stdout) != len(rows) + 1:
    raise SystemExit('Chime 装包检查失败，排名服务没有逐条作答')
wrong = [name for (name, _, _, words, expected), winner in zip(rows, rank.stdout[1:])
         if words.split(' ')[0 if winner == 255 else winner] != expected]
if wrong:
    raise SystemExit('Chime 装包检查失败，语境首选与预期不符：' + ' '.join(wrong))
PY
wanxiang_gram="$HOME/Library/Application Support/Shurufa/resource-packs/grammar-model-wanxiang/wanxiang-lts-zh-hans.gram"
if [[ -f "$wanxiang_gram" ]]; then
  rime_check --grammar "$wanxiang_gram" --set resources/eval/rime-smoke-grammar-v1.tsv
else
  echo "skipped: 未安装万象语法模型，跳过语法模型的装包检查" >&2
fi
# 检查只读包内数据；再验一次签名，确认它没有往包里写任何东西。
codesign --verify --deep --strict "$bundle"
printf 'Built: %s\n' "$bundle"
