"""Version lateral graders and refuse stale receipts without a manifest."""

import contextlib
import importlib.util
import io
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


community = load("provenance_community", "eval-prompt-community.py")
repair = load("provenance_repair", "eval-prompt-repair.py")
suite = load("provenance_suite", "eval-prompt-suite.py")
model_proxy = load("provenance_model_proxy", "prompt_eval_model_proxy.py")
provenance = community.provenance


def adapter_bindings():
    return [(repair.cases, "subprocess"), (repair.cases.previous, "subprocess"),
            (repair.cases.api, "VerifierSubprocess"), (repair.cases, "prepare"),
            (community, "cases")]


@contextlib.contextmanager
def isolated_repair_adapter():
    # The CLI installs process-wide grader bindings. A unit fixture must restore
    # shared imports, including prepare, even when an assertion or runner fails.
    with contextlib.ExitStack() as stack:
        for module, name in adapter_bindings():
            stack.enter_context(patch.object(module, name, getattr(module, name)))
        stack.enter_context(patch.object(community, "extra_source_files",
                                        getattr(community, "extra_source_files", ()), create=True))
        repair.attach_cases(community)
        yield


class RepairGenerationTests(unittest.TestCase):
    def test_adapter_bindings_restore_on_failure(self):
        bindings = adapter_bindings()
        originals = [getattr(module, name) for module, name in bindings]
        extra_present = hasattr(community, "extra_source_files")
        extra_original = getattr(community, "extra_source_files", None)
        with self.assertRaisesRegex(RuntimeError, "fixture interruption"):
            with isolated_repair_adapter():
                self.assertIs(repair.cases.previous.subprocess, community.sandbox.VerifierSubprocess)
                self.assertIsNot(repair.cases.prepare, originals[3])
                raise RuntimeError("fixture interruption")
        for (module, name), original in zip(bindings, originals):
            self.assertIs(getattr(module, name), original, name)
        self.assertEqual(hasattr(community, "extra_source_files"), extra_present)
        self.assertIs(getattr(community, "extra_source_files", None), extra_original)

    def test_lateral_api_changes_revision_and_cannot_resume_after_manifest_deletion(self):
        with isolated_repair_adapter(), tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template = root / "template"
            template.mkdir()
            profile = {"id": "fixture", "model": "no-provider", "base_url": "http://127.0.0.1:1"}
            settings = {"advanced": {"saved_models": [profile]}}
            (template / "settings.json").write_text(json.dumps(settings))
            binary = root / "not-executed"
            binary.write_text("synthetic binary; process is stubbed")
            api = root / "prompt_eval_extra_api.py"
            api.write_text("old synthetic grader generation")
            args = SimpleNamespace(output=root / "first", home_template=template,
                                   baseline=binary, candidate=binary, credential_cli=binary,
                                   xvfb=binary, model_id="fixture", model_alias="fixture",
                                   repetitions=1, cases="code_consult")
            proxy = SimpleNamespace(settings=settings, wire_shapes=[], close=Mock(),
                                    model_identity={"id": "fixture", "model": "no-provider",
                                                    "preset": None, "base_url": "http://127.0.0.1:1",
                                                    "endpoint_mode": None, "credential_ref": None})
            process = SimpleNamespace(stdout=json.dumps({"status": "Completed",
                                      "assistant_text": "100元折扣20%，应付80元"}), stderr="", returncode=0)
            with patch.object(repair.cases.api, "__file__", str(api)), \
                    patch.object(community.sandbox, "self_test"), \
                    patch.object(community.sandbox.shutil, "which", return_value=None), \
                    patch.object(community.sandbox, "isolation_available", return_value=True), \
                    patch.object(community.sandbox, "command", return_value=[str(binary)]) as command, \
                    patch.object(community, "ModelProxy", return_value=proxy), \
                    patch.object(community.subprocess, "run", return_value=process), \
                    contextlib.redirect_stdout(io.StringIO()):
                # 本测试桩掉整个沙箱层；live 驱动的隔离 fail-fast 同属被桩面，
                # 显式声明隔离可用以到达其真正要测的 grader-revision 钉。
                community.run(args)
                manifest = args.output / "manifest.json"
                first = json.loads(manifest.read_text())
                self.assertIn(api.name, first["source_hashes"])
                self.assertIn("eval-prompt-repair.py", first["source_hashes"])
                receipt = args.output / "results.jsonl"
                original = receipt.read_bytes() + b'{"interrupted":'
                receipt.write_bytes(original)
                manifest.unlink()
                api.write_text("new synthetic grader generation")
                with self.assertRaisesRegex(ValueError, "same grader_revision"):
                    community.run(args)
                self.assertEqual(receipt.read_bytes(), original)
                self.assertFalse(manifest.exists())
                self.assertFalse(receipt.with_name(receipt.name + ".incomplete-tail").exists())
                args.output = root / "second"
                community.run(args)
                second = json.loads((args.output / "manifest.json").read_text())
                self.assertNotEqual(first["grader_revision"], second["grader_revision"])
                self.assertGreater(command.call_count, 0)


class RunBindingAndSettingsFreezeTests(unittest.TestCase):
    """运行绑定、设置冻结与 extension-manifest 锁序（round-i 评审）。

    - 协议 manifest 与每条回执行携带 run_id（运行器铸造的单次运行 uuid，
      随 manifest 落盘；resume 复用既有 run_id 绑定同一运行），下游裁决/
      汇总据此核对单次运行；
    - 模型 profile 经 credential CLI 的活设置解析，base_url 等关键口径变化
      后 resume 必须拒绝（此前只钉模板与 id，profile 内容漂移会静默混行）；
    - wrapper 的 extension-manifest 检查+写入发生在 run.lock 所有权段内。
    """

    def fixture(self, root, model_identity=None):
        template = root / "template"
        template.mkdir()
        profile = {"id": "fixture", "model": "no-provider", "base_url": "http://127.0.0.1:1"}
        settings = {"advanced": {"saved_models": [profile]}}
        (template / "settings.json").write_text(json.dumps(settings))
        api = root / "prompt_eval_extra_api.py"
        api.write_text("synthetic grader generation")
        binary = root / "not-executed"
        binary.write_text("synthetic binary; process is stubbed")
        args = SimpleNamespace(output=root / "out", home_template=template,
                               baseline=binary, candidate=binary, credential_cli=binary,
                               xvfb=binary, model_id="fixture", model_alias="fixture",
                               repetitions=1, cases="code_consult")
        if model_identity is None:
            model_identity = {"id": "fixture", "model": "no-provider",
                              "preset": None, "base_url": "http://127.0.0.1:1",
                              "endpoint_mode": None, "credential_ref": None}
        proxy = SimpleNamespace(settings=settings, wire_shapes=[], close=Mock(),
                                model_identity=model_identity)
        process = SimpleNamespace(stdout=json.dumps({"status": "Completed",
                                  "assistant_text": "100元折扣20%，应付80元"}), stderr="", returncode=0)
        return args, proxy, process, api

    def run_stubbed(self, args, proxy, process, api, extension=None, extension_kind=None):
        with patch.object(repair.cases.api, "__file__", str(api)), \
                patch.object(community.sandbox, "self_test"), \
                patch.object(community.sandbox.shutil, "which", return_value=None), \
                patch.object(community.sandbox, "isolation_available", return_value=True), \
                patch.object(community.sandbox, "command", return_value=[str(args.baseline)]), \
                patch.object(community, "ModelProxy", return_value=proxy), \
                patch.object(community.subprocess, "run", return_value=process), \
                contextlib.redirect_stdout(io.StringIO()):
            community.run(args, extension=extension, extension_kind=extension_kind)

    def manifest_and_rows(self, output):
        manifest = json.loads((output / "manifest.json").read_text(encoding="utf-8"))
        rows = [json.loads(line) for line in
                (output / "results.jsonl").read_text(encoding="utf-8").splitlines() if line.strip()]
        return manifest, rows

    def test_manifest_and_receipts_carry_a_stable_run_id(self):
        with isolated_repair_adapter(), tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args, proxy, process, api = self.fixture(root)
            self.run_stubbed(args, proxy, process, api)
            manifest, rows = self.manifest_and_rows(args.output)
            self.assertRegex(manifest["run_id"], "^[0-9a-f]{16}$")
            # round-14 评审 P2-2 后运行身份为运行期铸造（uuid 截断 16 位），
            # 不再等于协议指纹——同配置两次独立运行各得独立 id，行键相同时
            # 人工裁决仍可凭 id 辨认标注归属。指纹仍可随时以
            # provenance.run_id(去除 run_id 位的 manifest) 重算。
            self.assertNotEqual(manifest["run_id"], community.provenance.run_id(manifest),
                                "新运行身份必须独立铸造，不得等于协议指纹")
            # round-3 复审 nit：run_id() docstring 所称「测试用它断言 run_id
            # 位被排除」在此显式钉死——仅翻转 run_id 位，协议指纹必须不变
            # （旧断言只证 minted id ≠ 指纹，翻转 run_id 的突变同样通过）。
            self.assertEqual(
                community.provenance.run_id(manifest),
                community.provenance.run_id({**manifest, "run_id": "deadbeef"}),
                "协议指纹必须排除 run_id 位")
            # 回执一致性：全部回执行携带同一运行身份。
            self.assertTrue(rows, "stubbed run must produce receipt rows")
            self.assertEqual({row["run_id"] for row in rows}, {manifest["run_id"]})
            # resume 重建同内容 manifest：run_id 复用已存身份保持稳定（与回执
            # 一致性随之保持），已完成运行不再重跑。
            self.run_stubbed(args, proxy, process, api)
            again, _ = self.manifest_and_rows(args.output)
            self.assertEqual(again["run_id"], manifest["run_id"])

    def test_model_profile_change_rejects_resume(self):
        with isolated_repair_adapter(), tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args, proxy, process, api = self.fixture(root)
            self.run_stubbed(args, proxy, process, api)
            first, rows = self.manifest_and_rows(args.output)
            receipt_bytes = (args.output / "results.jsonl").read_bytes()
            # profile 经 credential CLI 活设置解析（非 home 模板）：端点漂移后
            # resume 静默混行是真实花费风险。指纹只吃代理解析出的稳定身份
            # （路由口径字段），身份漂移必须被 manifest 等值核对拒绝——而
            # 代理运行期的 api_key/base_url 覆写不得影响指纹。
            proxy.model_identity["base_url"] = "http://127.0.0.1:9"
            with self.assertRaisesRegex(ValueError, "resume requires identical protocol"):
                self.run_stubbed(args, proxy, process, api)
            self.assertEqual((args.output / "results.jsonl").read_bytes(), receipt_bytes,
                             "被拒绝的 resume 不得追加任何回执行")

    def test_resume_accepts_a_fresh_proxy_with_the_same_identity(self):
        # r1 修复（评审 M1）：指纹此前包含代理每进程铸造的能力令牌，任何
        # 跨进程 resume 都必然失败。真实缺陷面即「新进程重建代理」：此处以
        # 一个全新的 ModelProxy 桩（不同 settings 对象、相同身份）续跑，
        # manifest 等值核对必须通过并复用已铸 run_id。
        with isolated_repair_adapter(), tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args, proxy, process, api = self.fixture(root)
            self.run_stubbed(args, proxy, process, api)
            first, rows = self.manifest_and_rows(args.output)
            fresh_proxy = SimpleNamespace(
                settings=json.loads(json.dumps(proxy.settings)),
                wire_shapes=[], close=Mock(),
                model_identity=dict(proxy.model_identity))
            self.assertIsNot(fresh_proxy, proxy)
            self.assertIsNot(fresh_proxy.settings, proxy.settings)
            self.assertEqual(fresh_proxy.model_identity, proxy.model_identity)
            self.run_stubbed(args, fresh_proxy, process, api)
            second, second_rows = self.manifest_and_rows(args.output)
            self.assertEqual(second["run_id"], first["run_id"])
            self.assertEqual({row["run_id"] for row in second_rows}, {first["run_id"]})

    def test_extension_manifest_is_registered_inside_the_run_lock(self):
        # A) 登记时序（round-14 评审 P3）：登记移入 _run_locked 全部核验之后——
        # 取锁前不落盘；主体被桩拒绝的运行不在输出目录留下任何清单。
        # B) 实际登记结果（2026-11-27 评审）：正常运行走真实登记路径，清单以
        # 调用方内容落盘；冲突登记（同型不同内容）被拒。
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            observed = {}
            original_acquire = community.legacy.acquire_output_lock

            def acquire(resolved):
                observed["at_lock"] = (Path(resolved) / "extension-manifest.json").exists()
                return original_acquire(resolved)

            with patch.object(community.legacy, "acquire_output_lock", acquire), \
                    patch.object(community, "_run_locked",
                                 side_effect=RuntimeError("stop before the run body")):
                with self.assertRaisesRegex(RuntimeError, "stop before the run body"):
                    community.run(SimpleNamespace(output=output, repetitions=1),
                                  extension={"suite": "fixture"}, extension_kind="retest")
            self.assertFalse(observed["at_lock"],
                             "extension-manifest 不得在取得 run.lock 之前落盘")
            self.assertFalse((output / "extension-manifest.json").exists(),
                             "主体核验拒绝的运行不得登记 extension-manifest")
        with isolated_repair_adapter(), tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args, proxy, process, api = self.fixture(root)
            self.run_stubbed(args, proxy, process, api,
                             extension={"suite": "fixture"}, extension_kind="retest")
            self.assertEqual(json.loads((args.output / "extension-manifest.json").read_text(encoding="utf-8")),
                             {"suite": "fixture"})
            with self.assertRaisesRegex(ValueError, "resume requires identical retest extension"):
                community.register_extension_manifest(args.output, {"suite": "other"}, "retest")

    def test_corrupt_extension_manifest_names_its_path(self):
        # round-4 评审 nit：损坏的 extension-manifest 读取此前抛裸
        # JSONDecodeError 不点名路径——其余运行产物读取同轮均已点名，
        # 这里对齐（失败关闭方向不变，只是诊断可定位）。
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            manifest = output / "extension-manifest.json"
            manifest.write_text("{not json", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, r"extension-manifest\.json: unreadable"):
                community.register_extension_manifest(output, {"suite": "fixture"}, "retest")

    # ---- 恢复与汇总的输入归属（round-16 评审 P2）----
    # - suite 恢复契约补钉 repetitions：改 --repetitions 续跑会改写运行计划
    #   分母、保留旧次数的已完成记录——原计划、已完成记录与未执行项失配
    #   （community 驱动的 identical-protocol 恢复早已拒绝，suite 此前漏钉）；
    # - community 恢复采用既有结果前核对回执归属：外来 run_id / 无绑定行
    #   混入会在模型花费发生后才被下游汇总拒绝（suite 同款守卫 round-14
    #   已建，community 此前漏钉）。

    STUB_REPORT = '{"status": "completed", "assistant_text": "ok", "tool_events": []}'

    def suite_args(self, root, repetitions):
        template = root / "template"
        template.mkdir(exist_ok=True)
        profile = {"id": "fixture", "model": "no-provider", "base_url": "http://127.0.0.1:1"}
        (template / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [profile]}}))
        binary = root / "stub-binary"
        binary.write_text("#!/bin/sh\nprintf '%s\\n' '" + self.STUB_REPORT + "'\n")
        binary.chmod(0o755)
        return SimpleNamespace(output=root / "out", home_template=template, binary=binary,
                               variant="candidate", model_id=["fixture"],
                               repetitions=repetitions, cases="consult")

    def run_suite(self, args):
        with contextlib.redirect_stdout(io.StringIO()):
            suite.run(args)

    def manifest_and_rows(self, output):
        manifest = json.loads((output / "manifest.json").read_text(encoding="utf-8"))
        rows = [json.loads(line) for line in
                (output / "results.jsonl").read_text(encoding="utf-8").splitlines() if line.strip()]
        return manifest, rows

    def test_suite_resume_requires_identical_repetitions(self):
        with isolated_repair_adapter(), tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = self.suite_args(root, repetitions=1)
            self.run_suite(args)
            manifest, rows = self.manifest_and_rows(args.output)
            self.assertTrue(rows, "stubbed suite run must produce receipt rows")
            receipt_bytes = (args.output / "results.jsonl").read_bytes()
            changed = self.suite_args(root, repetitions=2)
            with self.assertRaisesRegex(ValueError, "models and repetitions"):
                self.run_suite(changed)
            # 被拒绝的恢复不得改写 manifest 或追加回执：原计划与已完成记录
            # 保持一致。
            self.assertEqual((args.output / "results.jsonl").read_bytes(), receipt_bytes)
            self.assertEqual(self.manifest_and_rows(args.output)[0], manifest)
            # 同参数恢复：原计划/身份/已完成记录保持一致，不重跑已完成 turn。
            self.run_suite(args)
            again, again_rows = self.manifest_and_rows(args.output)
            self.assertEqual(again["run_id"], manifest["run_id"])
            self.assertEqual((args.output / "results.jsonl").read_bytes(), receipt_bytes)
            self.assertEqual(again_rows, rows)

    def test_community_resume_rejects_foreign_run_receipts(self):
        with isolated_repair_adapter(), tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args, proxy, process, api = self.fixture(root)
            self.run_stubbed(args, proxy, process, api)
            manifest, rows = self.manifest_and_rows(args.output)
            manifest_bytes = (args.output / "manifest.json").read_bytes()
            receipt_bytes = (args.output / "results.jsonl").read_bytes()
            # 外来 run_id 的回执混入 → 恢复在写入 manifest 前响亮拒绝。
            foreign = dict(rows[0], repetition=1, run_id="ffffffffffffffff")
            with (args.output / "results.jsonl").open("a", encoding="utf-8") as sink:
                sink.write(json.dumps(foreign, ensure_ascii=False) + "\n")
            with self.assertRaisesRegex(ValueError, "different run"):
                self.run_stubbed(args, proxy, process, api)
            self.assertEqual((args.output / "manifest.json").read_bytes(), manifest_bytes,
                             "被拒绝的恢复不得改写 manifest")
            self.assertEqual((args.output / "results.jsonl").read_bytes(),
                             receipt_bytes + (json.dumps(foreign, ensure_ascii=False) + "\n").encode("utf-8"),
                             "守卫只拒绝采用，不篡改既有字节")
            # 无绑定（缺 run_id）的行同样不可采用。
            unbound = {key: value for key, value in rows[0].items() if key != "run_id"}
            receipt = args.output / "results.jsonl"
            receipt.write_bytes(receipt_bytes + (json.dumps(unbound, ensure_ascii=False) + "\n").encode("utf-8"))
            with self.assertRaisesRegex(ValueError, "missing run_id"):
                self.run_stubbed(args, proxy, process, api)
            self.assertEqual((args.output / "manifest.json").read_bytes(), manifest_bytes)


class ModelIdentityStabilityTests(unittest.TestCase):
    """真实 ModelProxy 双实例身份稳定性（评审 r1 M1 的缺陷面即「新进程重建
    代理」）：身份只含活设置的路由口径字段，不含每进程能力令牌，因此同配
    置跨实例（≈跨进程）同指纹；上游 base_url 漂移改变指纹；凭据值绝不入
    指纹。"""

    def _template(self, root, base_url="http://127.0.0.1:9", credential="k1"):
        template = root / "template"
        template.mkdir(parents=True, exist_ok=True)
        profile = {"id": "m", "model": "test-model", "preset": "custom",
                   "base_url": base_url,
                   "credential_ref": {"kind": "keyring", "id": credential}}
        settings = {"advanced": {"saved_models": [profile]}}
        (template / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        cli = root / "credential-cli"
        cli.write_text(
            "#!/usr/bin/env python3\n"
            "import json\nprint(json.dumps({'api_key': 'secret-do-not-hash'}))\n",
            encoding="utf-8")
        cli.chmod(0o755)
        return template, cli

    def test_two_fresh_proxies_share_one_identity_and_hash(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template, cli = self._template(root)
            first = model_proxy.ModelProxy(cli, template, "m")
            try:
                second = model_proxy.ModelProxy(cli, template, "m")
                try:
                    self.assertEqual(second.model_identity, first.model_identity)
                    self.assertEqual(
                        provenance.model_profile_hash(first.model_identity),
                        provenance.model_profile_hash(second.model_identity))
                finally:
                    second.close()
            finally:
                first.close()
            # The identity captures the upstream routing fields and neither
            # the credential value the CLI returned nor any per-instance
            # runtime state (the capability token minted per proxy).
            identity = first.model_identity
            self.assertEqual(identity["id"], "m")
            self.assertEqual(identity["base_url"], "http://127.0.0.1:9")
            self.assertNotIn("secret-do-not-hash", json.dumps(identity))
            capability = getattr(first, "_capability")
            self.assertNotIn(capability, json.dumps(identity))

    def test_upstream_endpoint_drift_changes_the_fingerprint(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template, cli = self._template(root)
            first = model_proxy.ModelProxy(cli, template, "m")
            try:
                before = provenance.model_profile_hash(first.model_identity)
            finally:
                first.close()
            self._template(root, base_url="http://127.0.0.1:10")
            second = model_proxy.ModelProxy(cli, template, "m")
            try:
                after = provenance.model_profile_hash(second.model_identity)
            finally:
                second.close()
            self.assertNotEqual(before, after)

    def test_credential_ref_drift_changes_the_fingerprint(self):
        # r2 评审 minor（覆盖缺口）：credential_ref 在身份内，换凭据条目
        # 必须改变指纹——resume 才能拒绝「同端点、换凭据」的漂移。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template, cli = self._template(root, credential="k1")
            first = model_proxy.ModelProxy(cli, template, "m")
            try:
                before = provenance.model_profile_hash(first.model_identity)
            finally:
                first.close()
            self._template(root, credential="k2")
            second = model_proxy.ModelProxy(cli, template, "m")
            try:
                after = provenance.model_profile_hash(second.model_identity)
            finally:
                second.close()
            self.assertNotEqual(before, after)



class CaseSourceFilesNamespaceModuleTests(unittest.TestCase):
    def test_module_without_file_is_skipped_not_crash(self):
        # (r): namespace-package style modules carry no __file__; the walker
        # must skip their own hash entry with the same falsy convention the
        # child filter uses instead of a raw AttributeError, while still
        # hashing real children and following lateral prompt_eval_* imports.
        from types import ModuleType
        with tempfile.TemporaryDirectory() as directory:
            child_file = Path(directory) / "prompt_eval_child.py"
            child_file.write_text("# fixture child\n", encoding="utf-8")
            unrelated_file = Path(directory) / "unrelated_child.py"
            unrelated_file.write_text("# not followed\n", encoding="utf-8")
            root = ModuleType("prompt_eval_namespace_root")
            child = ModuleType("prompt_eval_child")
            child.__file__ = str(child_file)
            unrelated = ModuleType("unrelated_child")
            unrelated.__file__ = str(unrelated_file)
            root.child = child
            root.unrelated = unrelated
            files = provenance.case_source_files(root)
            self.assertEqual(files, [child_file.resolve()])



if __name__ == "__main__":
    unittest.main()
