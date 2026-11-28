#!/usr/bin/env python3
"""按 resources/rime.lock.json 下载、校验并展开 librime 与万象方案，预编译出一份干净的方案目录。

输出固定在 `target/rime/`：`librime/`（官方 macOS 通用构建，含插件）、`shared/`（OpenCC 数据）、
`wanxiang-template/`（方案与预编译的 `build/`，不含任何用户词典）。`crates/rime-core` 的契约测试
每次从模板克隆一份独立的用户目录。本机已装万象语法模型时一并克隆进模板，没有就跳过。
"""
import argparse
import hashlib
import json
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path

import download_retry

ROOT = Path(__file__).resolve().parents[1]
LOCK = ROOT / "resources/rime.lock.json"
DEFAULT_OUT = ROOT / "target/rime"
GRAMMAR = Path.home() / "Library/Application Support/Shurufa/resource-packs/grammar-model-wanxiang/wanxiang-lts-zh-hans.gram"
CHUNK = 1 << 20


def digest(path: Path) -> str:
    sha = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(CHUNK), b""):
            sha.update(block)
    return sha.hexdigest()


def fetch(artifact: dict, destination: Path) -> None:
    url = artifact["url"]
    if not url.startswith("https://"):
        raise SystemExit(f"{artifact['name']}: refusing a non-HTTPS source")
    print(f"  fetching {artifact['name']} ({artifact['size'] / 1e6:.2f} MB)", file=sys.stderr)
    staged = tempfile.NamedTemporaryFile(dir=destination.parent, delete=False)
    staged_path = Path(staged.name)
    try:
        with staged:
            with download_retry.urlopen(url, timeout=300) as response:
                size = 0
                while block := response.read(CHUNK):
                    size += len(block)
                    if size > artifact["size"]:
                        raise SystemExit(f"{artifact['name']}: response is larger than the lock")
                    staged.write(block)
    except BaseException:
        staged_path.unlink(missing_ok=True)
        raise
    actual = digest(staged_path)
    size = staged_path.stat().st_size
    if actual != artifact["sha256"] or size != artifact["size"]:
        staged_path.unlink(missing_ok=True)
        raise SystemExit(
            f"{artifact['name']}: expected {artifact['sha256']} at {artifact['size']} bytes, got {actual} at {size}"
        )
    staged_path.replace(destination)


def members_inside(names: list[str], destination: Path) -> None:
    root = destination.resolve()
    for name in names:
        if not (root / name).resolve().is_relative_to(root):
            raise SystemExit(f"archive member escapes the destination: {name}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    arguments = parser.parse_args()
    lock = json.loads(LOCK.read_text(encoding="utf-8"))
    out = arguments.out
    stamp = out / ".ready"
    signature = json.dumps(sorted(artifact["sha256"] for artifact in lock["artifacts"]))
    if stamp.is_file() and stamp.read_text(encoding="utf-8") == signature:
        print(out)
        return
    downloads = out / "dl"
    downloads.mkdir(parents=True, exist_ok=True)
    paths = {}
    for artifact in lock["artifacts"]:
        destination = downloads / artifact["name"]
        if not (
            destination.is_file()
            and destination.stat().st_size == artifact["size"]
            and digest(destination) == artifact["sha256"]
        ):
            fetch(artifact, destination)
        paths[artifact["name"]] = destination
    library, deps, template, shared = out / "librime", out / "deps", out / "wanxiang-template", out / "shared"
    for directory in (library, deps, template, shared):
        shutil.rmtree(directory, ignore_errors=True)
        directory.mkdir(parents=True)
    for name, destination in (("rime-33e7814-macOS-universal.tar.bz2", library), ("rime-deps-33e7814-macOS-universal.tar.bz2", deps)):
        with tarfile.open(paths[name]) as archive:
            members_inside(archive.getnames(), destination)
            archive.extractall(destination, filter="data")
    with zipfile.ZipFile(paths["rime-wanxiang-base.zip"]) as archive:
        members_inside(archive.namelist(), template)
        archive.extractall(template)
    shutil.copytree(deps / "share/opencc", shared / "opencc")
    if GRAMMAR.is_file():
        # APFS 克隆，不占额外空间；没有语法模型时方案照常工作，只是整句不带搭配分。
        subprocess.run(["cp", "-c", str(GRAMMAR), str(template / GRAMMAR.name)], check=True)
    else:
        print(f"  grammar model not installed, skipping: {GRAMMAR}", file=sys.stderr)
    deployer = library / "dist/bin/rime_deployer"
    # 官方构建的工具不带 LC_RPATH，靠环境变量找到旁边的 librime。
    subprocess.run(
        [str(deployer), "--build", str(template), str(shared), str(template / "build")],
        check=True,
        env={"DYLD_LIBRARY_PATH": str(library / "dist/lib")},
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    for leftover in list(template.glob("*.userdb")) + [template / "user.yaml", template / "installation.yaml"]:
        if leftover.is_dir():
            shutil.rmtree(leftover)
        else:
            leftover.unlink(missing_ok=True)
    if not (template / "build/wanxiang.schema.yaml").is_file():
        raise SystemExit("rime_deployer did not produce build/wanxiang.schema.yaml")
    stamp.write_text(signature, encoding="utf-8")
    print(out)


if __name__ == "__main__":
    main()
