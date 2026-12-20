#!/usr/bin/env python3
"""Tests for the canonical host-surface generator."""

from __future__ import annotations

import importlib.util
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "generate_host_surfaces", ROOT / "scripts/generate_host_surfaces.py"
)
assert SPEC and SPEC.loader
GEN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GEN)


def snapshot(root: Path) -> dict[str, bytes]:
    return {
        str(path.relative_to(root)): path.read_bytes()
        for path in root.rglob("*")
        if path.is_file()
    }


def local_markdown_links(markdown: str) -> list[str]:
    links: list[str] = []
    for match in re.finditer(r"!?\[[^\]]*\]\(([^)]+)\)", markdown):
        target = match.group(1).strip()
        if target.startswith("<") and ">" in target:
            target = target[1 : target.index(">")]
        else:
            target = target.split(maxsplit=1)[0]
        if target.startswith(("#", "http://", "https://", "mailto:")):
            continue
        links.append(target.split("#", 1)[0])
    return links


class GenerateHostSurfacesTests(unittest.TestCase):
    def test_unchanged_surface_requires_no_write_permission(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "surface.json"
            path.write_text("{}\n")
            with mock.patch.object(Path, "write_text", side_effect=PermissionError("read-only surface")):
                GEN.write_text(path, "{}\n")

    def test_new_provider_locations_are_declared_in_contract(self) -> None:
        config = GEN.load_config(ROOT)
        self.assertEqual(config["providers"]["muse"]["plugin_root"], "plugins/muse")
        self.assertEqual(config["providers"]["cursor"]["manifest"], "plugins/cursor/.cursor-plugin/plugin.json")
        self.assertEqual(config["providers"]["antigravity"]["manifest"], "plugins/antigravity/plugin.json")
        for host, root in GEN.BUNDLE_ARTIFACTS.items():
            self.assertEqual(Path(config["providers"][host]["plugin_root"]), root)

    def test_standalone_bundles_are_regular_complete_and_deterministic(self) -> None:
        config = GEN.load_config(ROOT)
        with tempfile.TemporaryDirectory() as tmp:
            first, second = Path(tmp) / "first", Path(tmp) / "second"
            GEN.generate(ROOT, first)
            GEN.generate(ROOT, second)
            for host, relative in GEN.BUNDLE_ARTIFACTS.items():
                with self.subTest(host=host):
                    bundle = first / relative
                    self.assertEqual(snapshot(bundle), snapshot(second / relative))
                    self.assertFalse(any(p.is_symlink() for p in bundle.rglob("*")))
                    manifest = json.loads((first / config["providers"][host]["manifest"]).read_text())
                    # Portable Agent Plugins discovers the fixed skills/ directory.
                    declared = manifest.get("skills", ["./skills"])
                    if "hooks" in manifest:
                        declared.append(manifest["hooks"])
                    for path in declared:
                        resolved = (bundle / path).resolve()
                        resolved.relative_to(bundle.resolve())
                        self.assertTrue(resolved.exists(), path)
                    pending = list((bundle / "skills").glob("*/SKILL.md"))
                    self.assertEqual(len(pending), len(config["skills"]))
                    visited = set()
                    while pending:
                        document = pending.pop()
                        if document in visited:
                            continue
                        visited.add(document)
                        for target in local_markdown_links(document.read_text()):
                            resolved = (document.parent / target).resolve()
                            resolved.relative_to(bundle.resolve())
                            self.assertTrue(resolved.exists(), target)
                            if resolved.suffix == ".md":
                                pending.append(resolved)
                    self.assertGreater(len(visited), len(config["skills"]))
                    for filename in GEN.CODEX_WORKFLOW_RUNTIME_FILES:
                        self.assertTrue((bundle / GEN.CODEX_WORKFLOW_RUNTIME_DEST / filename).is_file())
                    self.assertEqual((bundle / "rally-release.json").read_bytes(), (first / "rally-release.json").read_bytes())

    def test_cursor_bundle_contains_the_complete_muse_payload_with_native_hooks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp)
            GEN.generate(ROOT, dest)
            expected = snapshot(dest / GEN.MUSE_ARTIFACT)
            expected.pop(".claude-plugin/plugin.json")
            expected.pop("hooks/hooks.json")
            expected[".cursor-plugin/plugin.json"] = (dest / ".cursor-plugin/plugin.json").read_bytes()
            expected["hooks/cursor.json"] = (dest / "hooks/cursor.json").read_bytes()
            self.assertEqual(snapshot(dest / GEN.CURSOR_ARTIFACT), expected)

    def test_antigravity_portable_bundle_contains_skills_and_native_hooks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp)
            GEN.generate(ROOT, dest)
            bundle = dest / GEN.ANTIGRAVITY_ARTIFACT
            manifest = json.loads((bundle / "plugin.json").read_text())
            self.assertEqual(manifest["$schema"], "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json")
            self.assertNotIn("hooks", manifest)
            self.assertFalse((bundle / "hooks").exists())
            self.assertTrue((bundle / "hooks.json").exists())
            hooks_doc = json.loads((bundle / "hooks.json").read_text())
            self.assertIn("agent-rally-point", hooks_doc)
            self.assertIn("PreToolUse", hooks_doc["agent-rally-point"])
            expected = snapshot(dest / GEN.MUSE_ARTIFACT)
            for path in (".claude-plugin/plugin.json", "hooks/hooks.json", "hooks/rally-coordination-hook.sh"):
                expected.pop(path)
            expected["plugin.json"] = (bundle / "plugin.json").read_bytes()
            expected["hooks.json"] = (bundle / "hooks.json").read_bytes()
            self.assertEqual(snapshot(bundle), expected)

    def test_check_cli_rejects_planted_bundle_edits(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp).resolve()
            for relative in (".codex-plugin", "skills", "docs", "dynamic-workflows", "hooks"):
                shutil.copytree(ROOT / relative, source / relative)
            for relative in (GEN.CONFIG_PATH, Path("crates/rally-cli/Cargo.toml")):
                target = source / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / relative, target)
            GEN.generate(source, source)
            command = ["python3", str(ROOT / "scripts/generate_host_surfaces.py"), "--root", str(source), "--check"]
            clean = subprocess.run(command, capture_output=True, text=True)
            self.assertEqual(clean.returncode, 0, clean.stderr)
            for relative in GEN.BUNDLE_ARTIFACTS.values():
                with self.subTest(bundle=relative):
                    path = source / relative / "skills/rally-workflows/core/packet.mjs"
                    original = path.read_bytes()
                    path.write_bytes(original + b"\n// planted drift\n")
                    try:
                        result = subprocess.run(command, capture_output=True, text=True)
                        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                        self.assertIn(f"drift: {path}", result.stderr)
                    finally:
                        path.write_bytes(original)

    def test_muse_bundle_is_unambiguous_self_contained_and_deterministic(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            first, second = Path(tmp) / "first", Path(tmp) / "second"
            GEN.generate(ROOT, first)
            GEN.generate(ROOT, second)
            bundle = first / "plugins/muse"
            self.assertTrue((bundle / ".claude-plugin/plugin.json").is_file())
            self.assertEqual(snapshot(bundle), snapshot(second / "plugins/muse"))
            self.assertFalse(any(p.is_symlink() for p in bundle.rglob("*")))
            self.assertFalse((first / ".muse-plugin").exists())
            for other in ("plugin.json", ".muse-plugin", ".codex-plugin"):
                self.assertFalse((bundle / other).exists(), other)
            manifest = json.loads((bundle / ".claude-plugin/plugin.json").read_text())
            config = GEN.load_config(ROOT)
            self.assertEqual(manifest["skills"], [f"./skills/{s}" for s in sorted(config["skills"])])
            for skill in manifest["skills"]:
                self.assertTrue((bundle / skill / "SKILL.md").is_file())
            pending = list((bundle / "skills").glob("*/SKILL.md"))
            visited = set()
            while pending:
                document = pending.pop()
                if document in visited:
                    continue
                visited.add(document)
                for target in local_markdown_links(document.read_text()):
                    resolved = (document.parent / target).resolve()
                    resolved.relative_to(bundle.resolve())
                    self.assertTrue(resolved.exists(), target)
                    if resolved.suffix == ".md":
                        pending.append(resolved)
            self.assertGreater(len(visited), len(config["skills"]))
            self.assertEqual((bundle / "rally-release.json").read_bytes(), (first / "rally-release.json").read_bytes())

    def test_muse_compatible_hooks_follow_contract(self) -> None:
        config = GEN.load_config(ROOT)
        surfaces = GEN.render_hook_surfaces(config)
        hooks = json.loads(surfaces[Path("plugins/muse/hooks/hooks.json")])["hooks"]
        self.assertEqual(set(hooks), {p["events"]["muse"] for p in config["hooks"]["phases"]})
        for phase in config["hooks"]["phases"]:
            group = hooks[phase["events"]["muse"]][0]
            hook = group["hooks"][0]
            self.assertEqual(hook["timeout"], phase["timeout_ms"] // 1000)
            self.assertEqual(group.get("matcher"), phase.get("matchers", {}).get("muse"))
            self.assertEqual(hook.get("async", False), phase.get("async", {}).get("muse", False))
            self.assertEqual(hook["command"],
                f'RALLY_HOOK_SOURCE=plugin RALLY_HOOK_HOST_TIMEOUT_MS={phase["timeout_ms"]} '
                f'"${{CLAUDE_PLUGIN_ROOT}}/hooks/rally-coordination-hook.sh" {phase["phase"]} muse')

    def test_cursor_plugin_commands_resolve_from_consumer_repository(self) -> None:
        config = GEN.load_config(ROOT)
        manifests = GEN.render_plugin_surfaces(config, GEN.cargo_version(ROOT))
        manifest = json.loads(manifests[Path(".cursor-plugin/plugin.json")])
        hooks = json.loads(GEN.render_hook_surfaces(config)[Path(manifest["hooks"])])["hooks"]
        self.assertEqual(manifest["skills"], [f"./skills/{s}" for s in sorted(config["skills"])])
        self.assertEqual(set(hooks), {p["events"]["cursor"] for p in config["hooks"]["phases"]})
        with tempfile.TemporaryDirectory() as tmp:
            plugin, consumer = Path(tmp) / "plugin with spaces", Path(tmp) / "consumer"
            (plugin / "hooks").mkdir(parents=True)
            consumer.mkdir()
            (plugin / "hooks/rally-coordination-hook.sh").write_text(
                'printf "%s|%s|%s|%s" "$1" "$2" "$RALLY_HOOK_SOURCE" "$RALLY_HOOK_HOST_TIMEOUT_MS"\n'
            )
            for phase in config["hooks"]["phases"]:
                hook = hooks[phase["events"]["cursor"]][0]
                self.assertEqual(hook["timeout"], phase["timeout_ms"] // 1000)
                self.assertEqual(hook.get("matcher"), phase.get("matchers", {}).get("cursor"))
                result = subprocess.run(["bash", "-c", hook["command"]], cwd=consumer,
                    env={**os.environ, "CURSOR_PLUGIN_ROOT": str(plugin)}, capture_output=True, text=True, check=True)
                self.assertEqual(result.stdout, f"{phase['phase']}|cursor|plugin|{phase['timeout_ms']}")

    def test_release_digest_covers_new_surfaces_and_bundle_payloads(self) -> None:
        config = GEN.load_config(ROOT)
        surfaces = {**GEN.render_plugin_surfaces(config, GEN.cargo_version(ROOT)), **GEN.render_hook_surfaces(config)}
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp)
            GEN.generate(ROOT, dest)
            bundles = {root: dest / root for root in GEN.BUNDLE_ARTIFACTS.values()}
            def digest():
                return GEN.digest_inputs(surfaces, {}, dest / GEN.CODEX_ARTIFACT,
                    bundles=bundles)
            before = digest()
            for relative in (Path(".cursor-plugin/plugin.json"), Path("hooks/cursor.json")):
                original = surfaces[relative]
                surfaces[relative] += "\n"
                self.assertNotEqual(before, digest(), str(relative))
                surfaces[relative] = original
            for path in sorted(p for bundle in bundles.values() for p in bundle.rglob("*")):
                if not path.is_file() or path.name == "rally-release.json":
                    continue
                original = path.read_bytes()
                path.write_bytes(original + b"\n")
                self.assertNotEqual(before, digest(), str(path))
                path.write_bytes(original)

    def test_compare_path_rejects_identical_symlink_payload(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            actual, expected = root / "actual", root / "expected"
            actual.mkdir()
            expected.mkdir()
            (expected / "packet.mjs").write_text("// identical bytes\n")
            (actual / "packet.mjs").symlink_to(expected / "packet.mjs")
            self.assertEqual(GEN.compare_path(actual, expected), [f"symlink: {actual / 'packet.mjs'}"])

    def test_cargo_version_ignores_brackets_inside_package_values(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cargo = root / "crates/rally-cli/Cargo.toml"
            cargo.parent.mkdir(parents=True)
            cargo.write_text(
                '[package]\nauthors = ["A [Team]"]\nversion = "9.8.7"\n'
                "\n[dependencies]\nserde = \"1\"\n",
                encoding="utf-8",
            )
            self.assertEqual(GEN.cargo_version(root), "9.8.7")

    def test_user_invocable_false_survives_regeneration(self) -> None:
        """A sub-skill hidden from the host slash menu must stay hidden.

        `render_skill` rewrites the whole frontmatter block from the contract, so
        a `user-invocable: false` added by hand to SKILL.md survives exactly
        until the next regeneration. That is how the flag added in 7a7dc04 was
        silently reverted: the generator emitted only `name` and `description`,
        and the drift check then reported the HAND edit as the stale side.

        Reds if the key is dropped from `render_skill` or from the contract.
        """
        config = GEN.load_config(ROOT)
        hidden = [
            skill_id
            for skill_id, meta in config["skills"].items()
            if meta.get("user-invocable") is False
        ]
        self.assertTrue(
            hidden,
            "the contract must still declare which sub-skills stay out of the menu",
        )
        for skill_id in hidden:
            for host in ("claude_code", "codex"):
                rendered = GEN.render_skill(ROOT, config, skill_id, host)
                self.assertIn(
                    "user-invocable: false",
                    rendered.split("---")[1],
                    f"{skill_id} ({host}) must render the hidden flag in its frontmatter",
                )
            on_disk = (ROOT / GEN.SKILL_ROOT / skill_id / "SKILL.md").read_text(
                encoding="utf-8"
            )
            self.assertIn("user-invocable: false", on_disk.split("---")[1])

    def test_every_shipped_skill_body_fits_the_smallest_host_limit(self) -> None:
        config = GEN.load_config(ROOT)
        limit = config["skill_body_limit"]["bytes"]
        self.assertTrue(config["skill_body_limit"]["source"])
        for skill_id in sorted(config["skills"]):
            path = ROOT / GEN.SKILL_ROOT / skill_id / "SKILL.md"
            _, body = GEN.split_frontmatter(path.read_text(encoding="utf-8"), path)
            self.assertLessEqual(len(body.encode("utf-8")), limit, skill_id)
            for host in ("claude_code", "codex", "muse", "cursor", "antigravity"):
                GEN.render_skill(ROOT, config, skill_id, host)

    def test_oversized_skill_body_fails_generation(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            shutil.copytree(ROOT / "config", root / "config")
            config = GEN.load_config(root)
            skill = root / GEN.SKILL_ROOT / "agent-rally-point" / "SKILL.md"
            skill.parent.mkdir(parents=True)
            limit = config["skill_body_limit"]["bytes"]
            skill.write_text("---\nname: x\n---\n" + "a" * (limit + 1), encoding="utf-8")
            with self.assertRaisesRegex(GEN.GenerationError, "skill body is"):
                GEN.render_skill(root, config, "agent-rally-point", "antigravity")
            skill.write_text("---\nname: x\n---\n" + "a" * limit, encoding="utf-8")
            GEN.render_skill(root, config, "agent-rally-point", "antigravity")

    def test_repository_surfaces_are_current(self) -> None:
        self.assertEqual(GEN.check(ROOT), [])

    def test_native_effect_registry_matches_hook_classifier(self) -> None:
        config = GEN.load_config(ROOT)
        registry = GEN.native_effects(config)
        hook = (ROOT / "hooks/rally-coordination-hook.sh").read_text(encoding="utf-8")
        shell_names = {
            "pure_read": "_RALLY_NATIVE_PURE_READ_TOOLS",
            "opaque_shell": "_RALLY_NATIVE_OPAQUE_SHELL_TOOLS",
            "mutation": "_RALLY_NATIVE_MUTATION_TOOLS",
        }
        seen: set[str] = set()
        for effect, shell_name in shell_names.items():
            match = re.search(
                rf"^{re.escape(shell_name)}='([^']+)'$",
                hook,
                flags=re.MULTILINE,
            )
            self.assertIsNotNone(match, f"hook is missing {shell_name}")
            hook_tools = json.loads(match.group(1))
            self.assertEqual(hook_tools, registry[effect])
            lowered = {tool.lower() for tool in hook_tools}
            self.assertTrue(seen.isdisjoint(lowered), f"overlapping effect tools: {effect}")
            seen.update(lowered)

        # Rust owns the native classification; pin its consts to the same
        # registry so the shell arrays above and hook_runtime.rs cannot
        # silently diverge (build plan 2026-08-15, chunk C4).
        rust_names = {
            "pure_read": "PURE_READ_TOOLS",
            "opaque_shell": "OPAQUE_SHELL_TOOLS",
            "mutation": "MUTATION_TOOLS",
        }
        hook_runtime = (
            ROOT / "crates/rally-cli/src/hook_runtime.rs"
        ).read_text(encoding="utf-8")
        for effect, const_name in rust_names.items():
            match = re.search(
                r"^pub\(crate\) const "
                rf"(?:{const_name}): &\[&str\] = &\[(.*)\];$",
                hook_runtime,
                flags=re.MULTILINE,
            )
            self.assertIsNotNone(
                match, f"hook_runtime.rs is missing {const_name}"
            )
            rust_tools = json.loads(f"[{match.group(1)}]")
            self.assertEqual(
                rust_tools,
                registry[effect],
                f"hook_runtime.rs {const_name} diverges from "
                "config/host-integrations.json",
            )

        max_targets_match = re.search(
            r"^pub\(crate\) const MAX_TARGETS: usize = (\d+);$",
            hook_runtime,
            flags=re.MULTILINE,
        )
        self.assertIsNotNone(
            max_targets_match, "hook_runtime.rs is missing MAX_TARGETS"
        )
        self.assertEqual(max_targets_match.group(1), "16")

    def test_codex_before_write_uses_wrapper_until_native_matcher_is_proven(self) -> None:
        config = GEN.load_config(ROOT)
        codex = json.loads(GEN.render_hook_surfaces(config)[Path(".codex/hooks.json")])
        description = codex.get("description", "")
        self.assertIn("native matcher evidence", description)
        self.assertIn("wrapper classifies", description)
        groups = codex["hooks"]["PreToolUse"]
        before_write = [
            group
            for group in groups
            if any("before-write codex" in hook.get("command", "") for hook in group["hooks"])
        ]
        self.assertEqual(len(before_write), 1)
        self.assertNotIn("matcher", before_write[0])

    def test_codex_hook_surface_matches_01443_schema_and_timeout_units(self) -> None:
        config = GEN.load_config(ROOT)
        codex = json.loads(GEN.render_hook_surfaces(config)[Path(".codex/hooks.json")])
        self.assertEqual(set(codex), {"description", "hooks"})

        expected = {
            phase["events"]["codex"]: phase["timeout_ms"] // 1000
            for phase in config["hooks"]["phases"]
            if "codex" in phase["events"]
        }
        actual = {
            event: groups[0]["hooks"][0]["timeout"]
            for event, groups in codex["hooks"].items()
        }
        self.assertEqual(actual, expected)

    def test_each_launcher_declares_the_same_budget_as_its_host_field(self) -> None:
        surfaces = GEN.render_hook_surfaces(GEN.load_config(ROOT))
        for path, contents in surfaces.items():
            parsed = json.loads(contents)
            event_map = (
                parsed["hooks"]
                if "hooks" in parsed
                else parsed["agent-rally-point"]
            )
            for event, groups in event_map.items():
                for group in groups:
                    for hook in group.get("hooks", [group]):
                        declaration = re.search(
                            r"RALLY_HOOK_HOST_TIMEOUT_MS=(\d+)", hook["command"]
                        )
                        self.assertIsNotNone(declaration, (str(path), event))
                        self.assertEqual(int(declaration[1]), hook["timeout"] * 1000)
                        if event not in ("PreToolUse", "preToolUse"):
                            self.assertEqual(hook["timeout"], 30)

    def test_only_stop_is_async_on_claude(self) -> None:
        # Stop is advisory and must not hold the turn end; every other event
        # feeds Claude or guards an edit and stays synchronous.
        surfaces = GEN.render_hook_surfaces(GEN.load_config(ROOT))
        for path in (Path("hooks/hooks.json"), Path(".claude/settings.json")):
            surface = json.loads(surfaces[path])
            actual = {
                event: groups[0]["hooks"][0].get("async", False)
                for event, groups in surface["hooks"].items()
            }
            self.assertEqual(
                actual,
                {"SessionStart": False, "UserPromptSubmit": False,
                 "PreToolUse": False, "Stop": True},
                str(path),
            )
        for path in (Path(".codex/hooks.json"), Path(".cursor/hooks.json")):
            self.assertNotIn('"async"', surfaces[path], str(path))

    def test_claude_hook_surfaces_use_documented_second_timeouts(self) -> None:
        config = GEN.load_config(ROOT)
        surfaces = GEN.render_hook_surfaces(config)
        expected = {
            phase["events"]["claude_code"]: phase["timeout_ms"] // 1000
            for phase in config["hooks"]["phases"]
            if "claude_code" in phase["events"]
        }
        for path in (Path("hooks/hooks.json"), Path(".claude/settings.json")):
            surface = json.loads(surfaces[path])
            actual = {
                event: groups[0]["hooks"][0]["timeout"]
                for event, groups in surface["hooks"].items()
            }
            self.assertEqual(actual, expected, str(path))

    def test_generation_is_deterministic_and_artifact_is_self_contained(self) -> None:
        with tempfile.TemporaryDirectory() as first_tmp, tempfile.TemporaryDirectory() as second_tmp:
            first = Path(first_tmp)
            second = Path(second_tmp)
            GEN.generate(ROOT, first)
            GEN.generate(ROOT, second)
            self.assertEqual(snapshot(first), snapshot(second))
            artifact = first / "plugins/codex/.codex-plugin"
            self.assertTrue(
                (artifact / "skills/rally-workflows/references/decomposition.md").is_file()
            )
            runtime = artifact / GEN.CODEX_WORKFLOW_RUNTIME_DEST
            self.assertEqual(
                {path.name for path in runtime.iterdir() if path.is_file()},
                set(GEN.CODEX_WORKFLOW_RUNTIME_FILES),
            )
            for filename in GEN.CODEX_WORKFLOW_RUNTIME_FILES:
                self.assertEqual(
                    (runtime / filename).read_bytes(),
                    (
                        ROOT
                        / GEN.CODEX_WORKFLOW_RUNTIME_SOURCE
                        / filename
                    ).read_bytes(),
                )
            self.assertEqual(
                (artifact / GEN.CODEX_WORKFLOW_NOTICE_DEST).read_bytes(),
                (ROOT / GEN.CODEX_WORKFLOW_NOTICE_SOURCE).read_bytes(),
            )
            for relative in GEN.CODEX_PACKAGED_REFERENCE_FILES:
                expected = (ROOT / relative).read_bytes()
                if relative in {
                    Path("dynamic-workflows/PROTOCOL.md"),
                    Path("dynamic-workflows/COORDINATION.md"),
                }:
                    # These npm-facing docs link publicly; the host bundles the
                    # four targets locally. All other bytes must remain exact.
                    for target in (
                        "skills/rally-workflows/SKILL.md",
                        "docs/ORCHESTRATOR_SEAM.md",
                        "docs/SPEC-lead-agent.md",
                        "docs/JSON_ENVELOPE.md",
                    ):
                        public = f"https://github.com/tyroneross/agent-rally-point/blob/main/{target}"
                        expected = expected.replace(public.encode(), f"../{target}".encode())
                self.assertEqual(
                    (artifact / relative).read_bytes(),
                    expected,
                )
            skill_text = (
                artifact / "skills/rally-workflows/SKILL.md"
            ).read_text(encoding="utf-8")
            self.assertIn(
                'node "$RALLY_FLOW_CORE/workstream-lint.mjs"',
                skill_text,
            )
            self.assertIn(
                'node "$RALLY_FLOW_CORE/packet.mjs"',
                skill_text,
            )
            self.assertFalse(any(path.is_symlink() for path in artifact.rglob("*")))

            fanout_url = (runtime / "fanout.mjs").resolve().as_uri()
            limiter_url = (runtime / "limiter.mjs").resolve().as_uri()
            script = f"""
                import {{ liveAgentsFromRoom, resolveFanout }} from {json.dumps(fanout_url)};
                import {{ createLimiter }} from {json.dumps(limiter_url)};
                const live = liveAgentsFromRoom({{
                  data: {{ room: {{ squads: [], composition: {{ over_budget: true }} }} }},
                }});
                const result = resolveFanout({{
                  readyTasks: 8,
                  roomOverBudget: live.over_budget,
                }});
                const run = createLimiter(result.effective_max);
                const limited = await run(async () => "packaged-runtime-ok");
                process.stdout.write(JSON.stringify({{ result, limited }}));
            """
            imported = subprocess.run(
                ["node", "--input-type=module", "--eval", script],
                check=True,
                capture_output=True,
                text=True,
            )
            imported_result = json.loads(imported.stdout)
            result = imported_result["result"]
            self.assertEqual(result["effective_max"], 1)
            self.assertEqual(result["limiting_factors"], ["room_output_pressure"])
            self.assertEqual(imported_result["limited"], "packaged-runtime-ok")

    def test_all_reachable_packaged_markdown_links_resolve_inside_artifact(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp)
            GEN.generate(ROOT, dest)
            artifact = (dest / GEN.CODEX_ARTIFACT).resolve()
            unresolved = []
            pending = [
                skill.resolve()
                for skill in sorted((artifact / "skills").glob("*/SKILL.md"))
            ]
            visited: set[Path] = set()
            local_edges = 0
            while pending:
                document = pending.pop(0)
                if document in visited:
                    continue
                visited.add(document)
                markdown = document.read_text(encoding="utf-8")
                for target in local_markdown_links(markdown):
                    local_edges += 1
                    if not target:
                        unresolved.append(
                            f"{document.relative_to(artifact)} -> empty local target"
                        )
                        continue
                    resolved = (document.parent / target).resolve()
                    try:
                        relative = resolved.relative_to(artifact)
                    except ValueError:
                        unresolved.append(
                            f"{document.relative_to(artifact)} -> {target} escapes artifact"
                        )
                        continue
                    if not resolved.exists():
                        unresolved.append(
                            f"{document.relative_to(artifact)} -> {relative} is missing"
                        )
                        continue
                    if resolved.suffix.lower() == ".md" and resolved not in visited:
                        pending.append(resolved)
            self.assertEqual(unresolved, [])
            self.assertIn(artifact / "skills/rally-session-handoff/SKILL.md", visited)
            self.assertIn(
                artifact / "skills/rally-session-handoff/references/recall-comparison.md",
                visited,
            )
            self.assertEqual(len(visited), 16)
            self.assertEqual(local_edges, 23)

    def test_packaged_workflow_commands_run_from_empty_consumer_repo(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "generated"
            GEN.generate(ROOT, dest)
            runtime = (
                dest
                / GEN.CODEX_ARTIFACT
                / GEN.CODEX_WORKFLOW_RUNTIME_DEST
            ).resolve()

            consumer = Path(tmp) / "consumer"
            consumer.mkdir()
            subprocess.run(
                ["git", "init", "--quiet"],
                cwd=consumer,
                check=True,
                capture_output=True,
                text=True,
            )
            descriptor = consumer / "workstream.json"
            descriptor.write_text(
                json.dumps(
                    {
                        "workstream": "packaged-smoke",
                        "description": "prove package commands ignore consumer cwd",
                        "tasks": [
                            {
                                "id": "p01",
                                "intent": "verify packaged workflow tools",
                                "owns": "read-only",
                                "validation": "Confirm the rendered packet is present.",
                                "validation_recipe": "none",
                                "output": "one rendered task packet",
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )

            linted = subprocess.run(
                ["node", str(runtime / "workstream-lint.mjs"), str(descriptor)],
                cwd=consumer,
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertIn("workstream descriptor is valid", linted.stdout)

            packet = subprocess.run(
                [
                    "node",
                    str(runtime / "packet.mjs"),
                    str(descriptor),
                    "--run",
                    "packaged-smoke",
                    "--task",
                    "p01",
                ],
                cwd=consumer,
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertIn("# Task packet — p01", packet.stdout)

    def test_codex_manifest_paths_resolve_from_marketplace_plugin_root(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp)
            GEN.generate(ROOT, dest)
            plugin_root = dest / "plugins/codex"
            manifest = json.loads(
                (plugin_root / ".codex-plugin/plugin.json").read_text()
            )

            declared = [
                manifest["skills"],
                manifest["interface"]["composerIcon"],
                manifest["interface"]["logo"],
            ]
            for relative in declared:
                resolved = (plugin_root / relative).resolve(strict=True)
                resolved.relative_to(plugin_root.resolve())

            self.assertTrue(
                (
                    plugin_root
                    / manifest["skills"]
                    / "agent-rally-point/SKILL.md"
                ).is_file()
            )

    def test_release_identity_uses_cargo_version_and_content_digest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp)
            GEN.generate(ROOT, dest)
            identity = json.loads((dest / "rally-release.json").read_text())
            self.assertEqual(identity["version"], GEN.cargo_version(ROOT))
            self.assertRegex(
                identity["generated_surface_digest"], r"^sha256:[0-9a-f]{64}$"
            )
            self.assertEqual(
                (dest / "rally-release.json").read_bytes(),
                (dest / "plugins/codex/rally-release.json").read_bytes(),
            )
            self.assertEqual(
                (dest / "rally-release.json").read_bytes(),
                (
                    dest
                    / "plugins/codex/.codex-plugin/rally-release.json"
                ).read_bytes(),
            )

    def test_compare_path_reports_content_drift(self) -> None:
        with tempfile.TemporaryDirectory() as actual_tmp, tempfile.TemporaryDirectory() as expected_tmp:
            actual = Path(actual_tmp) / "surface.json"
            expected = Path(expected_tmp) / "surface.json"
            actual.write_text('{"version":"old"}\n')
            expected.write_text('{"version":"new"}\n')
            self.assertEqual(GEN.compare_path(actual, expected), [f"drift: {actual}"])

    def test_compare_path_skips_git_ignored_extra_files(self) -> None:
        """A host-written file that git ignores is not generator drift; an
        unignored extra file still is."""
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            actual = repo / "generated"
            expected = Path(tmp) / "expected"
            (actual / "host-written").mkdir(parents=True)
            expected.mkdir()
            subprocess.run(["git", "init", "-q", str(repo)], check=True)
            (repo / ".git" / "info" / "exclude").write_text("**/host-written/\n")
            for root in (actual, expected):
                (root / "manifest.json").write_text("{}\n")
            ignored = actual / "host-written" / "SKILL.md"
            ignored.write_text("local only\n")
            self.assertEqual(GEN.compare_path(actual, expected), [])
            stray = actual / "stray.md"
            stray.write_text("not ignored\n")
            self.assertEqual(GEN.compare_path(actual, expected), [f"extra: {stray}"])

    def test_artifact_destination_rejects_broad_or_misnamed_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaises(GEN.GenerationError):
                GEN.validate_artifact_dest(Path("/"), ROOT, root)
            with self.assertRaises(GEN.GenerationError):
                GEN.validate_artifact_dest(root / "artifact", ROOT, root)
            with self.assertRaises(GEN.GenerationError):
                GEN.validate_artifact_dest(Path.home() / ".codex-plugin", ROOT, root)

    def test_artifact_only_generation_includes_release_identity(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            artifact = Path(tmp) / ".codex-plugin"
            GEN.generate(ROOT, Path(tmp), artifact_only=True, artifact_dest=artifact)
            self.assertEqual(
                (artifact / "rally-release.json").read_bytes(),
                (ROOT / "rally-release.json").read_bytes(),
            )

    def test_artifact_copy_strips_ds_store_from_symlinked_skill_tree(self) -> None:
        with tempfile.TemporaryDirectory() as source_tmp, tempfile.TemporaryDirectory() as dest_tmp:
            source = Path(source_tmp)
            skill = source / "skills/demo"
            skill.mkdir(parents=True)
            (skill / "SKILL.md").write_text(
                "---\nname: demo\ndescription: demo\n---\n\nbody\n",
                encoding="utf-8",
            )
            (skill / ".DS_Store").write_text("cruft", encoding="utf-8")
            (skill / "reference.md").write_text("reference", encoding="utf-8")
            plugin_skills = source / ".codex-plugin/skills"
            plugin_skills.mkdir(parents=True)
            (plugin_skills / "demo").symlink_to("../../skills/demo")
            config = {
                "skill_body_limit": {"bytes": 24000, "binding_host": "test", "source": "test"},
                "skills": {
                    "demo": {
                        "name": "demo",
                        "description": "demo",
                        "overlays": {"codex": {}},
                    }
                }
            }
            dest = Path(dest_tmp)
            manifest = json.dumps({"skills": "./.codex-plugin/skills"}) + "\n"
            GEN.copy_codex_artifact(source, dest, config, manifest)
            artifact = dest / GEN.CODEX_ARTIFACT
            self.assertTrue((artifact / "skills/demo/reference.md").is_file())
            self.assertFalse(any(path.name == ".DS_Store" for path in artifact.rglob("*")))

    def test_release_digest_covers_packaged_skill_references(self) -> None:
        config = GEN.load_config(ROOT)
        surfaces = {
            **GEN.render_plugin_surfaces(config, GEN.cargo_version(ROOT)),
            **GEN.render_hook_surfaces(config),
        }
        skills = {
            GEN.SKILL_ROOT / skill_id / "SKILL.md": GEN.render_skill(
                ROOT, config, skill_id, "claude_code"
            )
            for skill_id in sorted(config["skills"])
        }
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp)
            GEN.copy_codex_artifact(
                ROOT,
                dest,
                config,
                surfaces[Path(".codex-plugin/plugin.json")],
            )
            artifact = dest / GEN.CODEX_ARTIFACT
            before = GEN.digest_inputs(surfaces, skills, artifact)
            reference = (
                artifact
                / "skills/rally-workflows/references/decomposition.md"
            )
            reference.write_text(
                reference.read_text(encoding="utf-8") + "\ndigest regression\n",
                encoding="utf-8",
            )
            after = GEN.digest_inputs(surfaces, skills, artifact)
        self.assertNotEqual(before, after)

    def test_host_overlay_changes_only_packaged_codex_frontmatter(self) -> None:
        config = GEN.load_config(ROOT)
        version = GEN.cargo_version(ROOT)
        surfaces = {
            **GEN.render_plugin_surfaces(config, version),
            **GEN.render_hook_surfaces(config),
        }
        claude_skills = {
            GEN.SKILL_ROOT / skill_id / "SKILL.md": GEN.render_skill(
                ROOT, config, skill_id, "claude_code"
            )
            for skill_id in sorted(config["skills"])
        }
        with tempfile.TemporaryDirectory() as before_tmp:
            before_root = Path(before_tmp)
            GEN.copy_codex_artifact(
                ROOT,
                before_root,
                config,
                surfaces[Path(".codex-plugin/plugin.json")],
            )
            before_digest = GEN.digest_inputs(
                surfaces,
                claude_skills,
                before_root / GEN.CODEX_ARTIFACT,
            )
        config["skills"]["mini-loop"]["overlays"]["codex"] = {
            "description": "Codex-specific test description."
        }
        codex = GEN.render_skill(ROOT, config, "mini-loop", "codex")
        claude = GEN.render_skill(ROOT, config, "mini-loop", "claude_code")
        self.assertIn("Codex-specific test description.", codex)
        self.assertNotIn("Codex-specific test description.", claude)
        with tempfile.TemporaryDirectory() as after_tmp:
            after_root = Path(after_tmp)
            GEN.copy_codex_artifact(
                ROOT,
                after_root,
                config,
                surfaces[Path(".codex-plugin/plugin.json")],
            )
            after_digest = GEN.digest_inputs(
                surfaces,
                claude_skills,
                after_root / GEN.CODEX_ARTIFACT,
            )
        self.assertNotEqual(before_digest, after_digest)


if __name__ == "__main__":
    unittest.main()
