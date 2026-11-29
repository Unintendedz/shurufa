#!/usr/bin/env python3
"""核对 librime 路径的两份输入：锁文件只指向带校验和的 HTTPS 构件，自有方案不引用脚本组件。"""

import json
import string
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LOCK = ROOT / "resources/rime.lock.json"
SCHEMA = ROOT / "resources/rime/shurufa.schema.yaml"
PREPARE = ROOT / "scripts/prepare_rime.py"


class RimeResourcesTests(unittest.TestCase):
    def test_lock_pins_every_artifact(self):
        artifacts = json.loads(LOCK.read_text(encoding="utf-8"))["artifacts"]
        self.assertTrue(artifacts)
        names = [artifact["name"] for artifact in artifacts]
        self.assertEqual(len(names), len(set(names)))
        for artifact in artifacts:
            with self.subTest(artifact=artifact["name"]):
                self.assertEqual(set(artifact), {"name", "version", "url", "sha256", "size"})
                self.assertTrue(artifact["url"].startswith("https://github.com/"))
                self.assertTrue(artifact["url"].endswith("/" + artifact["name"]))
                self.assertEqual(len(artifact["sha256"]), 64)
                self.assertTrue(set(artifact["sha256"]) <= set(string.hexdigits.lower()))
                self.assertIsInstance(artifact["size"], int)
                self.assertGreater(artifact["size"], 0)

    def test_prepare_script_names_the_locked_artifacts(self):
        prepare = PREPARE.read_text(encoding="utf-8")
        for artifact in json.loads(LOCK.read_text(encoding="utf-8"))["artifacts"]:
            with self.subTest(artifact=artifact["name"]):
                self.assertIn(f'"{artifact["name"]}"', prepare)

    def test_schema_loads_no_script_components(self):
        # librime-lua 的组件名都以 lua_ 开头；方案里不出现这个前缀，prepare_rime.py 也不保留该插件。
        self.assertNotIn("lua_", SCHEMA.read_text(encoding="utf-8"))
        self.assertIn('PLUGINS = {"librime-octagram.dylib"}', PREPARE.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
