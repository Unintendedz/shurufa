#!/usr/bin/env python3
"""用固定版本的官方 Chime 权重、Rust 解码器与 Apple MLX 构建独立的离线整句服务。"""
import argparse
import hashlib
import json
import os
import platform
from pathlib import Path
import shutil
import subprocess
import tarfile
import zipfile

from migrate_rime_user_pack import typed_forms

ROOT = Path(__file__).resolve().parents[1]
LOCK = json.loads((ROOT / 'resources/chime.lock.json').read_text())
WORK = ROOT / 'target/chime' / LOCK['commit']
SOURCE = WORK / ('chime-' + LOCK['commit'])
SYS = WORK / 'mlx-sys-0.7.0'
WHEEL = WORK / 'mlx'


def digest(path):
    with path.open('rb') as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()


def download(name):
    url, expected = LOCK['artifacts'][name]
    path = WORK / name
    if not path.is_file() or digest(path) != expected:
        pending = path.with_suffix('.part')
        subprocess.run(['curl', '-fLsS', '--retry', '3', '-o', str(pending), url], check=True)
        if digest(pending) != expected:
            raise ValueError(f'{name} 的 SHA-256 不匹配')
        pending.replace(path)
    return path


def write_changed(path, text):
    if not path.exists() or path.read_text() != text:
        path.write_text(text)


def unpack_zip(archive, member, target):
    target.parent.mkdir(parents=True, exist_ok=True)
    with archive.open(member) as source, target.open('wb') as output:
        shutil.copyfileobj(source, output)


def prepare_build():
    for name, directory in [('source.tar.gz', SOURCE), ('mlx-sys.crate', SYS)]:
        path = download(name)
        stamp = directory / '.shurufa-extracted'
        if not stamp.is_file():
            with tarfile.open(path) as archive:
                archive.extractall(WORK, filter='data')
            stamp.touch()
    wheel = download('mlx-metal.whl')
    if not (WORK / 'wheel-ready').exists():
        with zipfile.ZipFile(wheel) as archive:
            for name in archive.namelist():
                if not name.endswith('/') and ('/licenses/' in name or name.startswith('mlx/')):
                    unpack_zip(archive, name, WORK / name)
        (WORK / 'wheel-ready').touch()

    # 只改锁定依赖的构建方式。官方 C 包装照常编译并生成绑定，底层链接同版本 Apple 预编译库。
    with tarfile.open(WORK / 'mlx-sys.crate') as archive:
        original = archive.extractfile(SYS.name + '/build.rs').read().decode()
    start = original.index('    // build the mlx-c project')
    end = original.index('    println!("cargo:rustc-link-lib=c++");', start)
    build = '''    let runtime = PathBuf::from(env::var("CHIME_MLX_RUNTIME").unwrap());
    config.define("MLX_C_USE_SYSTEM_MLX", "ON");
    config.define("MLX_C_BUILD_EXAMPLES", "OFF");
    config.define("MLX_DIR", runtime.join("share/cmake/MLX"));
    config.define("CMAKE_PREFIX_PATH", &runtime);
    let dst = config.build();
    publish_native_sources(&dst, mlx_c_root);
    println!("cargo:rustc-link-search=native={}/build/lib", dst.display());
    println!("cargo:rustc-link-search=native={}/lib", runtime.display());
    println!("cargo:rustc-link-lib=static=mlxc");
    println!("cargo:rustc-link-lib=dylib=mlx");
'''
    write_changed(SYS / 'build.rs', original[:start] + build + original[end:])
    bin_dir = SOURCE / 'apps/cli/src/bin'
    (bin_dir / 'shurufa-chime.rs').unlink(missing_ok=True)
    entry = bin_dir / 'shurufa-chime/main.rs'
    entry.parent.mkdir(parents=True, exist_ok=True)
    for source in (ROOT / 'platforms/macos/chime').glob('*.rs'):
        write_changed(entry.with_name(source.name), source.read_text())
    # 保留入口到共享读音表的相对路径，两边都使用同一个全拼匹配实现。
    table = (entry.parent / '../../../shared/chime/readings.rs').resolve()
    table.parent.mkdir(parents=True, exist_ok=True)
    write_changed(table, (ROOT / 'shared/chime/readings.rs').read_text())
    config = WORK / 'cargo.toml'
    write_changed(config, 'paths = [' + json.dumps(str(SYS)) + ']\n')
    env = dict(os.environ, CARGO_TARGET_DIR=str(ROOT / 'target/macos-cargo'),
               CHIME_MLX_RUNTIME=str(WHEEL), MLX_RS_METAL_PATH=str(WHEEL / 'lib'),
               MACOSX_DEPLOYMENT_TARGET='14.0', CMAKE_OSX_DEPLOYMENT_TARGET='14.0',
               CFLAGS='-mmacosx-version-min=14.0', CXXFLAGS='-mmacosx-version-min=14.0',
               RUSTFLAGS='-C link-arg=-Wl,-rpath,@executable_path/../Frameworks')
    subprocess.run(['cargo', '--config', str(config), 'build', '--locked', '--release',
                    '-p', 'chime-cli', '--bin', 'shurufa-chime'], env=env, cwd=SOURCE, check=True)
    if int(platform.mac_ver()[0].split('.')[0]) >= 14:
        subprocess.run(['cargo', '--config', str(config), 'test', '--locked', '--release',
                        '-p', 'chime-cli', '--bin', 'shurufa-chime'],
                       env=env | {'DYLD_LIBRARY_PATH': str(WHEEL / 'lib')}, cwd=SOURCE, check=True)


def stage(contents):
    assets = contents / 'Resources/Chime'
    frameworks, helpers = contents / 'Frameworks', contents / 'Helpers'
    for path in [frameworks, helpers, assets / 'licenses']:
        path.mkdir(parents=True, exist_ok=True)
    shutil.copy2(ROOT / 'target/macos-cargo/release/shurufa-chime', helpers / 'ShurufaChime')
    for lib in (WHEEL / 'lib').glob('*.dylib'):
        shutil.copy2(lib, frameworks / lib.name)
    shutil.copy2(WHEEL / 'lib/mlx.metallib', assets)
    for name in ['LICENSE-MIT', 'LICENSE-APACHE', 'NOTICE']:
        shutil.copy2(SOURCE / name, assets / 'licenses' / name)
    shutil.copy2(ROOT / 'resources/licenses/chime-mlx-rs-MIT.txt', assets / 'licenses')
    for license_file in WORK.glob('*.dist-info/licenses/**/*'):
        if license_file.is_file():
            shutil.copy2(license_file, assets / 'licenses' / ('mlx-' + license_file.name))
    with zipfile.ZipFile(download('release.zip')) as archive:
        for name in ['core.imedict', 'neural/model.safetensors', 'neural/config.json',
                     'neural/vocab.json', 'neural/token_pinyin.json', 'neural/version.json']:
            unpack_zip(archive, 'Chime.app/Contents/Resources/' + name, assets / name)

    # 排名服务按行读词元表（`编号<TAB>词元`）。带换行或制表符的词元写不进去；官方切分跳过空白，它们本来就切不出来。
    tokens = json.loads((assets / 'neural/vocab.json').read_text())
    rows = [(index, token) for index, token in enumerate(tokens) if token and not set(token) & set('\t\n\r')]
    kept = {index for index, _ in rows}
    if any(token.strip() for index, token in enumerate(tokens) if index not in kept):
        raise ValueError('词元表里有写不进 pieces.tsv 的非空白词元')
    (assets / 'pieces.tsv').write_text(''.join(f'{index}\t{token}\n' for index, token in rows))

    dictionary = ROOT / 'target/rime/template/dicts/zi.dict.yaml'
    readings = {}
    for line in dictionary.read_text().splitlines():
        fields = line.split('\t')
        if len(fields) >= 2 and len(fields[0]) == 1:
            readings.setdefault(fields[0], set()).update(typed_forms(fields[1]))
    (assets / 'readings.tsv').write_text(''.join(f"{c}\t{' '.join(sorted(v))}\n" for c, v in sorted(readings.items())))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('contents', type=Path, help='目标应用的 Contents 目录')
    args = parser.parse_args()
    WORK.mkdir(parents=True, exist_ok=True)
    prepare_build()
    stage(args.contents.resolve())
