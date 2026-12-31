"""Unit tests for the model-visible schema guard in mcp-server-contract-smoke.

Policy (ruling of 2026-11-05): the published Moonshot documents are the
sole shipping basis for the constrained-decoding wire — a live probe may
only ever tighten it, never widen it. The guard (check_schema_contract/
_walk_tool_schema) runs inside the CI fast-gate's
mcp-server-contract-smoke.py, shape-checking every bundled server's
tools/list result against exactly the keyword set those documents list,
mirroring the T11 engine pipeline (schema_sanitize.rs — the
document-precise Moonshot face landed on the wire via CodeWhale #143 and
the provider faces in #144/#145/#146; the 2026-11-24 close-out re-pin
carries that batch onto this repository's gitlink, so the pinned tree
ships this pipeline; the DeepSeek face, CodeWhale#147, remains open
upstream and is outside this mirror's scope):

- the whitelist is the MFJS specification's supported set, exactly — its
  字段定义 (field-definition) sections enumerate description, default, anyOf, properties,
  additionalProperties, items, type, enum, required, plus $defs/$ref under
  restricted support ("$defs 必须定义在 schema 的根级别 (root level)；$ref
  仅支持引用本文档内部的 subschema") — and its closing clause is the
  authority for everything else: "若官方规范中的某些概念、关键字或特性在
  本文档中未被提及，则表示当前 MFJS 尚未提供官方支持……我们不保证它们能在
  最终的结构化输出中产生稳定、符合预期的结果" (mfjs-spec.zh.md, fetched
  2026-11-05);
- the advisory keywords the document cannot express (title, $comment, $id —
  the annotation group is named outright: "暂不支持 title、$comment 等描述性
  元数据") are STRIPPED before validation, engine-side
  (strip_mfjs_advisory_keywords) and in this mirror: removal is
  semantics-lossless, so the tool still ships and the Moonshot wire carries
  only the documented set — a schema carrying them is green here, not red,
  while other providers keep receiving the full schema;
- since CodeWhale #176 the inclusive bound keywords (minLength, maxLength,
  minimum, maximum, minItems, maxItems) are no longer stripped:
  kimi_parameters_rejects_bounds_instead_of_stripping_real_constraints
  pins them as real constraints that fail closed (UnsupportedKeyword drops
  the whole tool), and this mirror now treats them as fail-closed too;
- the fail-closed set keeps the whole-tool drop: pattern, format, $schema,
  prefixItems, exclusive bounds, the inclusive bounds (above), and every
  other unlisted keyword has no
  removal equivalent ("暂不支持使用 prefixItems 或 unevaluatedItems 等方式
  模拟实现元组", "暂不支持如 exclusiveMinimum，exclusiveMaximum，
  minContains, maxContains 等复杂校验定义") and the validator silently
  drops the tool (UnsupportedKeyword / MissingType / InvalidSchemaNode).
  oneOf/allOf stay red here as a deliberate strictness over the shipped
  face: the engine converts a nested oneOf to anyOf and collapses a
  single-branch nested union, failing closed only on a multi-branch
  nested allOf (UnsupportedNestedAllOf), so the blanket red is stricter
  than the validator exactly on those conversions. A string/number
  `const` is disclosed the same way — the shipped engine translates it
  through the const→enum landing (type inference included; a bool/null
  or object/array const fails closed with UnsupportedConstLiteral, the
  scalar set being string/number/integer) while the mirror reds every
  const: `const` is outside the MFJS documented set, and the guard
  ships the document, not the engine's pragmatic extension. #683's
  evaluate_script was lost to the empty-`items` class (MissingType),
  which the shipped engine repairs (remove_empty_mfjs_items_schemas) —
  a repair class the mirror keeps flagging, never replicates;
- an enum whose values are not homogeneous float/int/str scalars is
  stripped ("枚举值我们只支持基础类型中的 float, int 和 str……并且不支持
  混合类型 (List 中的每个枚举值的类型必须相同，如不可以 str + int)");
  a surviving enum's values must still match its node's type; an EMPTY
  enum is deliberately kept by the strip (vacuously homogeneous) and
  fails closed in the validator — stripping it would silently widen an
  unsatisfiable constraint into "anything goes"
  (kimi_parameters_empty_enum_fails_closed_in_the_validator);
- "type" is a single concrete string (or absent in favor of anyOf with
  union-only siblings); a surviving keyword must be admissible for its
  node's type (an `enum` on an object or boolean node is
  InvalidKeywordValue); `default` is documented as Any — "这儿不做类型
  检查，需要调用者自行保证其值类型内容和所在位置期望的内容相匹配" — and
  the doc-precise engine matches the document (T11:
  kimi_parameters_ships_default_on_any_node_without_type_check), so the
  mirror admits `default` on every node and never checks its value;
  required names unique declared properties; a
  keyword explicitly present with a null value counts as present-and-invalid
  (never "absent"); the root is a typed object without composition (the
  Tool Use guide: "The root of `parameters` must be an `object`", and
  strict defaults to true — "true (default, omitting is equivalent to
  true)" — so the schema is enforced on the wire; a root union is flattened
  engine-side on the strict face of the conflicting documents and this
  guard stays red on it, a false alarm in the safe direction)
  (platform.kimi.ai/docs/api/tool-use.md, fetched 2026-11-05);
- the resource budgets hold (anyOf ≤ 500 branches, ≤ 3000 total
  properties, property depth ≤ 30, ≤ 1000 total enum values, ≤ 64
  structural depth, ≤ 120000 encoded bytes, enums above 250 entries capped
  at 75000 combined literal bytes). These budgets are aligned to the walle
  conf.go source defaults (source comparison, not a document clause,
  2026-11-05) — loosening one means changing the CodeWhale constants and
  this mirror in lockstep, not waiting for Moonshot. The 2026-11-04 probe
  observations (root unions, pattern/format/$schema/prefixItems/exclusive
  bounds/nested allOf accepted with 200 on the coding endpoint) are
  recorded observations and never widen this contract.

All bundled servers are currently compliant, so if the guard itself breaks
the smoke stays green (against compliant schemas a broken guard is exactly
as silent as a good one) — only the direct unit tests here turn red when
the guard rots. Both directions are pinned: the incident shape (itemless
array), items:{}, untyped items, tuple items, boolean schemas, list-typed /
non-string / unknown "type" values, typeless annotation-only nodes,
non-object schema values, $ref/$dynamicRef/$recursiveRef, empty or
sibling-polluted anyOf, non-root $defs, every fail-closed keyword (oneOf,
allOf, patternProperties, prefixItems, pattern, format, $schema,
exclusiveMinimum/exclusiveMaximum, contains, propertyNames,
not/if/then/else, dependentSchemas, draft-07 dependencies, unevaluated*,
contentSchema, const — red by the deliberate strictness disclosed above),
the per-type/budget deviations, the explicit-null keyword
values, the homogeneous-enum type mismatches, and the reviewer
counterexamples (object enum, 501-branch anyOf, empty enums,
null keyword values, oversized enum literals) must be red; advisory
keywords (stripped then passed, even malformed), stripped unsupported
enums, typed enums, typed unions within every budget, bare type:object
nodes (green: the engine repairs them, and the mirror counts the injected
properties toward the byte budget), `default` on any node with any value
(green: the document types it as Any and the doc-precise engine ships it
verbatim), and the real pptx
schema must be green. Every recursion lane that survives (properties,
additionalProperties, items, anyOf branches, $defs) has a red case pinning
it: the walker's recursion is not decorative, every lane is consumed by an
assertion. The wiring (the call site itself) is pinned by
check_schema_contract's return-value contract: check_protocol asserts the
returned count against the boot contract and prints it into the success
line, which raises the moment the call site is deleted; the unit test pins
the return value.

The real-pptx-schema green case loads the schema in a short-lived
subprocess, never by importing server.py into this process: on Windows the
server's import-time UTF-8 setup replaces sys.stdout with a fresh
TextIOWrapper over the shared console buffer, so an in-process import
leaves a wrapper whose release closes the buffer under the process's real
stdout — a later module in the same discovery run (the Windows diagnostics
tests) then dies with "ValueError: I/O operation on closed file" on its
first print (review #713 round 7, P2-2). When python-pptx is not installed
(the fast-gate discover runs before deps) the probe fails to import and
the case skips, exactly like the direct import it replaced; CI's green
coverage of the real schema comes from the smoke step later in the same
job (a real stdio pptx boot run through the same guard).

Since 2026-11-04 the real pptx schema is a per-layout anyOf: constrained
decoding channels complete a deep optional-field payload to its minimal
legal shape (layout+title-only pages), so slides.items is an anyOf union
of exactly one type:object branch per layout whose required lists the
fields that layout's renderer cannot draw without (the only 10/10-
compliant probe shape at +6% bytes; the all-fields-required control
falsified at +76% tokens). The union-level tests pin that shape on the
walker side — typed object branches beside anyOf stay green, the branch
budget boundary holds for object branches too, and duplicated property
names across branches accumulate into the total-properties budget — and
the real-schema cases pin the union itself (exactly one branch per
layout, single-value layout enums, required ⊆ declared properties,
properties total within budget). On the pre-anyOf base the engine
flattens the union back to all-optional semantics — the old behavior —
so the shape degrades safely backward.
"""
import importlib.util
import json
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SMOKE = ROOT / "scripts" / "mcp-server-contract-smoke.py"
# The pinned engine face this mirror ships against; see
# test_pinned_codewhale_gitlink_matches_registered_head. Re-blessed
# 2026-11-24 onto the T11 close-out head cc2adf8ef: the Moonshot face
# (#143) and the provider faces (#144/#145/#146) land on the gitlink, so
# the layer-2 source assertions flip from the pre-T11 tripwire to the
# shipped-face pins (anyOf cap 500, advisory strip, empty-items repair),
# verified against the populated tree before flipping the pin. The
# DeepSeek face (CodeWhale #147) was closed without merging and is outside this
# mirror's scope.
# 2026-11-28: 44142616 retains the mirrored Moonshot MFJS rules. The
# empty-schema fallback in CodeWhale #177 is in the Anthropic Messages adapter.
# 2026-12-06: 6ce9fdd5 adds OAuth response issuer validation (#181), the
# WHATWG base-URL authority bound (#182), quota retention across OAuth
# refresh (#186), image tool results kept on the wire (#189), and Plan-mode
# terminal-tool hiding (#190); the mirrored Moonshot MFJS rules are unchanged.
# 2026-12-06b: fc93cfb9 adds structured foreground-execution failure results
# (#191); the mirrored Moonshot MFJS rules are unchanged.
# 2026-12-11: 285d1d99b consumes CodeWhale #205 (backport of the published
# serde_json 1.0.157 into the fork's own Cargo.lock, clearing
# RUSTSEC-2026-0649/-0650/-0659) and #207 (Windows owned-credentials dir
# open retry in xai_credentials.rs); no tool-schema face moves.
# 2026-12-11b: 8f6cdac70 consumes CodeWhale #206 (Windows credentials dir
# DACL retry with a verified-owner check in xai_credentials.rs); no
# tool-schema face moves.
# 2026-12-11c: d94bfc07e6 adds the fork-carried bing-search-hardening
# review batch (CodeWhale #192, rebased onto 8f6cdac70); it touches only
# tools/web_search.rs, tools/web/{scrape,backend,contract}.rs, the
# CHANGELOG and docs/ENVIRONMENTS.md — no MCP/MFJS face moves, so the
# mirror constants below keep their shipped-face pins unchanged and only
# this gitlink pin re-blesses.
# 2026-12-11d: e52ed3c403 adds the batch's review-fix round (two review
# P2s): the rss probe budget, the carried-empty plain-SERP refetch and the
# caller-domain batch/retry gates touch only tools/web_search.rs — no
# MCP/MFJS face moves; only this gitlink pin re-blesses.
# 2026-12-11e: 7ae1f6545d adds the follow-up review round: the carried
# answer domain gate (web_search.rs only) and a reshaped slow-channel
# regression fixture — no MCP/MFJS face moves; only this gitlink pin
# re-blesses.
# 2026-12-15: d931822621 consumes the Bing rss search lanes plus the
# #126/#140 shell-gate and fleet test-role walls, #188 (Moonshot kimi-k3
# default), #204 (DeepSeek canonical-list predicates) and #209 (embed-host
# EngineHostOptions integration); the mirrored tool-schema face does not
# move (83/83 re-blessed on the re-pinned tree).
# 2026-12-17: a4ece58d9e consumes #211 (turn-bound host steer), #210 (host
# tool availability, MCP tool policy and session-policy integration), #212
# (shell glob-rejection fixture isolation) and #203 (custom-endpoint
# model-id namespaces); the mirrored tool-schema face is re-verified on the
# re-pinned tree.
# 2026-12-24: feda321208 consumes the 2026-12-23 batch (#215/#216/#217/
# #219/#222/#220/#213/#214/#221/#227/#183/#231/#228 and the #208 workspace
# dependency refresh with the ring->aws_lc_rs provider migration); the
# mirrored tool-schema face does not move (83/83 re-blessed on the
# re-pinned tree).
# 2026-12-31: a58c68ee59 consumes the #238 (Clippy 1.101 lint floor),
# #184 (per-tool strict shaping alignment), #218 (PAX-bounded tarball
# extraction), #235 (MiniMax official Messages route/env alignment), #239
# (audited workspace lock updates) and #240 (no recursive logging on TUI
# log writer fallback) batch; the mirrored tool-schema face does not move
# (83/83 re-blessed on the re-pinned tree).
_PINNED_CODEWHALE_GITLINK = "a58c68ee595ac32c99b660b65b16762fcb8ab7fa"
PPTX_SERVER = ROOT / "pinvou3-app" / "resources" / "mcp-servers" / "pptx" / "server.py"


def _load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


smoke = _load_module("mcp_contract_smoke_under_test", SMOKE)


def _load_pptx_schema():
    """Return the real pptx inputSchema, extracted in a subprocess.

    The import itself must not happen in this process (module docstring:
    the server's Windows import-time stream setup poisons later tests);
    the child only reports the schema as JSON. Any failure — python-pptx
    missing is the expected one — keeps the skip semantics of the direct
    import this replaced.
    """
    probe = (
        "import importlib.util, json, sys\n"
        "spec = importlib.util.spec_from_file_location('pptx_server_probe', sys.argv[1])\n"
        "module = importlib.util.module_from_spec(spec)\n"
        "spec.loader.exec_module(module)\n"
        "sys.stdout.write(json.dumps(module.TOOL_DEFS[0]['inputSchema'], ensure_ascii=True))\n"
    )
    try:
        proc = subprocess.run(
            [sys.executable, "-c", probe, str(PPTX_SERVER)],
            capture_output=True, text=True, encoding="utf-8", timeout=60,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        print(f"pptx schema probe failed to run ({error}); the real-schema case skips",
              file=sys.stderr)
        return None
    if proc.returncode != 0:
        if "No module named" not in proc.stderr:
            print(f"pptx schema probe exited {proc.returncode}: {proc.stderr[-400:]}",
                  file=sys.stderr)
        return None
    return json.loads(proc.stdout)


pptx_schema = _load_pptx_schema()


def _contract_message(schema):
    """Run the guard; return the offender-list text, or None when compliant."""
    try:
        smoke.check_schema_contract("t", [{"name": "tool", "inputSchema": schema}])
    except AssertionError as error:
        return str(error)
    return None


class SchemaContractWalkerTest(unittest.TestCase):
    def test_incident_shape_itemless_array_is_red(self):
        message = _contract_message(
            {"type": "object", "properties": {"slides": {"type": "array"}}})
        self.assertIsNotNone(message)
        self.assertIn("without concretely typed items", message)
        self.assertIn("slides", message)

    def test_empty_items_node_is_red(self):
        message = _contract_message({"type": "array", "items": {}})
        self.assertIsNotNone(message)
        self.assertIn("empty schema node", message)

    def test_untyped_items_node_is_red(self):
        message = _contract_message({"type": "array", "items": {"description": "x"}})
        self.assertIsNotNone(message)
        self.assertIn("without concretely typed items", message)

    def test_tuple_items_is_red(self):
        message = _contract_message({"type": "array", "items": [{"type": "string"}]})
        self.assertIsNotNone(message)
        self.assertIn("tuple", message)

    def test_union_with_untyped_branch_is_red(self):
        message = _contract_message(
            {"type": "array",
             "items": {"anyOf": [{"type": "string"}, {"description": "x"}]}})
        self.assertIsNotNone(message)
        self.assertIn("without concretely typed items", message)

    def test_one_of_keyword_is_red(self):
        # MFJS has no oneOf: ALLOWED_KEYWORDS rejects it outright
        # (UnsupportedKeyword), so a union must be spelled anyOf.
        message = _contract_message(
            {"type": "array",
             "items": {"oneOf": [{"type": "string"}, {"type": "null"}]}})
        self.assertIsNotNone(message)
        self.assertIn("unsupported keyword", message)
        self.assertIn("oneOf", message)

    def test_all_of_keyword_is_red(self):
        # Same as oneOf: allOf is outside the verified MFJS shape set even
        # when every branch is fully typed.
        message = _contract_message(
            {"type": "array",
             "items": {"allOf": [{"type": "string"}, {"maxLength": 5}]}})
        self.assertIsNotNone(message)
        self.assertIn("unsupported keyword", message)
        self.assertIn("allOf", message)

    def test_pattern_properties_keyword_is_red(self):
        # Pin the keyword ban on the last JSON-Schema name→schema map the
        # old walker recursed into: MFJS has no patternProperties.
        message = _contract_message(
            {"type": "object", "patternProperties": {".*": {"type": "string"}}})
        self.assertIsNotNone(message)
        self.assertIn("unsupported keyword", message)
        self.assertIn("patternProperties", message)

    def test_dollar_ref_is_red_as_property_and_as_items(self):
        message = _contract_message(
            {"type": "object",
             "definitions": {"w": {"type": "string"}},
             "properties": {"a": {"$ref": "#/definitions/w"},
                            "b": {"type": "array", "items": {"$ref": "#/definitions/w"}}}})
        self.assertIsNotNone(message)
        self.assertIn("$ref", message)

    def test_dynamic_and_recursive_ref_are_red(self):
        # Same indirection class as $ref: the guard cannot inspect the
        # target, so the shape underneath would go uninspected.
        for keyword in ("$dynamicRef", "$recursiveRef"):
            message = _contract_message({keyword: "#a"})
            self.assertIsNotNone(message, keyword)
            self.assertIn("not followed by this guard", message, keyword)

    def test_nested_array_without_items_is_red_at_inner_level(self):
        message = _contract_message({"type": "array", "items": {"type": "array"}})
        self.assertIsNotNone(message)
        self.assertIn("without concretely typed items", message)

    def test_empty_property_node_is_red(self):
        message = _contract_message({"type": "object", "properties": {"x": {}}})
        self.assertIsNotNone(message)
        self.assertIn("empty schema node", message)

    def test_boolean_schema_node_is_red(self):
        # true is semantically the empty schema: same class as {}, must be red.
        message = _contract_message({"type": "object", "properties": {"x": True}})
        self.assertIsNotNone(message)
        self.assertIn("boolean schema", message)

    def test_prefix_items_keyword_is_red(self):
        # Tuple semantics: legal JSON Schema, outside the verified MFJS
        # shape set like tuple items.
        message = _contract_message(
            {"type": "array", "items": {"type": "string"},
             "prefixItems": [{"type": "string"}]})
        self.assertIsNotNone(message)
        self.assertIn("prefixItems", message)

    def test_itemless_array_inside_additional_properties_is_red(self):
        # Pin the additionalProperties recursion lane: remove that recursion
        # and this case must stop turning red.
        message = _contract_message(
            {"type": "object", "additionalProperties": {"type": "array"}})
        self.assertIsNotNone(message)
        self.assertIn("additionalProperties", message)
        self.assertIn("without concretely typed items", message)

    def test_itemless_array_inside_union_branch_is_red(self):
        # Pin the anyOf branch recursion lane: any branch of a union may be
        # taken, so an itemless array in one branch is incident-shaped.
        message = _contract_message(
            {"type": "object",
             "properties": {"x": {"anyOf": [{"type": "array"}, {"type": "string"}]}}})
        self.assertIsNotNone(message)
        self.assertIn("anyOf[0]", message)
        self.assertIn("without concretely typed items", message)

    def test_list_typed_type_keyword_is_red(self):
        # Legal JSON Schema, but the engine sanitizer reads string types
        # only: the node arrives typeless downstream and MFJS drops the tool
        # (#683 class). Banned outright, not interpreted.
        message = _contract_message(
            {"type": "object", "properties": {"x": {"type": ["string"]}}})
        self.assertIsNotNone(message)
        self.assertIn("list-typed", message)

    def test_list_typed_incident_shape_is_red(self):
        # The incident shape encoded as a list type must not slip past the
        # array trigger (a plain string compare would miss it).
        message = _contract_message({"type": ["array"]})
        self.assertIsNotNone(message)
        self.assertIn("list-typed", message)

    def test_list_typed_inside_additional_properties_is_red(self):
        # The ban must hold at every recursion lane, not just properties.
        message = _contract_message(
            {"type": "object", "additionalProperties": {"type": ["array", "string"]}})
        self.assertIsNotNone(message)
        self.assertIn("additionalProperties", message)
        self.assertIn("list-typed", message)

    def test_non_string_type_value_is_red(self):
        # {"type": 1234}: the sanitizer reads string types only, so this
        # node arrives typeless and dies with MissingType.
        message = _contract_message({"type": "object", "properties": {"x": {"type": 1234}}})
        self.assertIsNotNone(message)
        self.assertIn("not a concrete MFJS string type", message)

    def test_non_concrete_type_string_is_red(self):
        # {"type": "Array"} is not a concrete MFJS type (case-sensitive
        # string compare upstream): same MissingType drop.
        message = _contract_message({"type": "object", "properties": {"x": {"type": "Array"}}})
        self.assertIsNotNone(message)
        self.assertIn("not a concrete MFJS string type", message)

    def test_typeless_annotation_node_is_red(self):
        # A non-empty node with no "type" and no anyOf is MissingType for
        # MFJS: {"description": ...} is the same silent tool-drop class as
        # the empty node, not an "always accept" wildcard.
        message = _contract_message(
            {"type": "object", "properties": {"x": {"description": "y"}}})
        self.assertIsNotNone(message)
        self.assertIn("no \"type\" and no anyOf", message)

    def test_typeless_enum_property_is_red(self):
        # {"enum": [...]} without a type reads as "any of these" in JSON
        # Schema but is MissingType for MFJS: the enum leaf must carry its
        # concrete type.
        message = _contract_message(
            {"type": "object", "properties": {"e": {"enum": ["a", "b"]}}})
        self.assertIsNotNone(message)
        self.assertIn("no \"type\" and no anyOf", message)

    def test_schema_list_value_is_red(self):
        # A list at a schema position ({"items": [[]]}, a list-valued
        # property) is InvalidSchemaNode upstream, not a silently-skipped
        # value.
        message = _contract_message({"type": "object", "properties": {"x": ["a"]}})
        self.assertIsNotNone(message)
        self.assertIn("MFJS requires an object", message)

    def test_empty_anyof_branch_list_is_red(self):
        message = _contract_message(
            {"type": "object", "properties": {"x": {"anyOf": []}}})
        self.assertIsNotNone(message)
        self.assertIn("non-empty branch list", message)

    def test_anyof_type_sibling_is_red(self):
        # MFJS allows only description beside anyOf (title is advisory and
        # stripped before the sibling check). The ENGINE actually passes
        # this shape: sanitize_for_kimi pushes the parent's "type" down
        # into the union branches, removes it from the parent, and drops
        # the bare-object-injected empty properties — the wire arrives as
        # a plain typeless anyOf the validator accepts. The mirror keeps
        # it red DELIBERATELY: the engine's rewrite is invisible to a
        # guard that sees the pre-sanitization schema, and a typed sibling
        # at an anyOf level is exactly the drift the per-layout pptx
        # branches must not regress into — a red here is the mirror being
        # stricter than the engine, not an engine-behavior claim.
        # On this bare typed fixture the injection pass adds "properties"
        # alongside "type" in the offender list, so the assertion pins
        # 'type' MEMBERSHIP in that list: admitting type beside anyOf
        # (converging with sanitize_for_kimi) leaves ['properties'] as the
        # only offender, this message keeps existing, and the missing
        # 'type' entry turns the pin red — the exact relaxation this red
        # exists to catch can no longer slip through silently.
        message = _contract_message(
            {"type": "object",
             "properties": {"x": {"type": "object", "anyOf": [{"type": "string"}]}}})
        self.assertIsNotNone(message)
        self.assertIn("anyOf sibling", message)
        self.assertIn("'type'", message)

    def test_content_schema_keyword_is_red(self):
        # contentSchema would otherwise be a hiding spot for an itemless
        # array; it is simply outside the MFJS keyword set.
        message = _contract_message(
            {"type": "object",
             "properties": {"r": {"type": "string", "contentSchema": {"type": "array"}}}})
        self.assertIsNotNone(message)
        self.assertIn("unsupported keyword", message)
        self.assertIn("contentSchema", message)

    def test_defs_outside_root_is_red(self):
        # $defs (and $id) are root-only for MFJS; elsewhere they are
        # InvalidKeywordValue, so a nested definition cannot act as a data
        # side channel either.
        message = _contract_message(
            {"type": "object",
             "properties": {"x": {"$defs": {}, "type": "string"}}})
        self.assertIsNotNone(message)
        self.assertIn("outside the schema root", message)

    def test_itemless_array_inside_defs_is_red(self):
        # $defs interiors recurse (an unreferenced definition must not be a
        # blind spot); draft-07 `definitions` is not an MFJS keyword and is
        # named by the keyword ban itself.
        message = _contract_message(
            {"type": "object",
             "$defs": {"a": {"type": "array"}},
             "definitions": {"b": {"type": "array"}}})
        self.assertIsNotNone(message)
        self.assertIn("$defs.a", message)
        self.assertIn("unsupported keyword", message)
        self.assertIn("definitions", message)

    def test_contains_keyword_is_red(self):
        message = _contract_message({"type": "array", "items": {"type": "string"}, "contains": {"type": "array"}})
        self.assertIsNotNone(message)
        self.assertIn("unsupported keyword", message)
        self.assertIn("contains", message)

    def test_property_names_keyword_is_red(self):
        message = _contract_message({"type": "object", "propertyNames": {"type": "array"}})
        self.assertIsNotNone(message)
        self.assertIn("unsupported keyword", message)
        self.assertIn("propertyNames", message)

    def test_not_and_conditional_keywords_are_red(self):
        message = _contract_message(
            {"type": "object",
             "not": {"type": "array"},
             "if": {"type": "array"},
             "then": {"type": "array"},
             "else": {"type": "array"}})
        self.assertIsNotNone(message)
        for keyword in ("not", "if", "then", "else"):
            self.assertIn(f"'{keyword}'", message)

    def test_dependent_schemas_and_dependencies_keywords_are_red(self):
        message = _contract_message(
            {"type": "object",
             "dependentSchemas": {"a": {"type": "array"}},
             "dependencies": {"b": {"type": "array"}, "c": ["x"]}})
        self.assertIsNotNone(message)
        self.assertIn("dependentSchemas", message)
        self.assertIn("dependencies", message)

    def test_unevaluated_keywords_are_red(self):
        message = _contract_message(
            {"type": "object",
             "unevaluatedProperties": {"type": "array"},
             "unevaluatedItems": True})
        self.assertIsNotNone(message)
        self.assertIn("unevaluatedProperties", message)
        self.assertIn("unevaluatedItems", message)

    def test_guard_wiring_returns_walked_tool_count(self):
        # Wiring pin: check_protocol asserts this return value against the
        # boot contract and prints it into the success line, both of which
        # raise the moment the call site is deleted — the walker's own unit
        # tests cannot pin the call site. Roots stay object-typed: a
        # parameters root must be a typed object (RootMustBeObject), so a
        # scalar root is not a compliant tool schema to count.
        walked = smoke.check_schema_contract("t", [
            {"name": "a", "inputSchema": {"type": "object",
                                          "properties": {"x": {"type": "string"}}}},
            {"name": "b", "inputSchema": {"type": "object",
                                          "properties": {"y": {"type": "array",
                                                               "items": {"type": "string"}}}}},
        ])
        self.assertEqual(walked, 2)

    def test_non_object_input_schema_is_red(self):
        message = _contract_message("not-a-schema")
        self.assertIsNotNone(message)
        self.assertIn("inputSchema", message)

    # ── Per-type keyword admissibility and value typing (round 7, P2-3) ──
    # A keyword surviving the whitelist can still be InvalidKeywordValue on
    # its node's type; these pin the reviewer counterexamples that the
    # whitelist-only guard wrongly passed.

    def test_default_on_any_node_is_green(self):
        # Document-precise `default`: the specification types it as Any —
        # "这儿不做类型检查，需要调用者自行保证其值类型内容和所在位置期望
        # 的内容相匹配" — and the doc-precise engine ships it verbatim on
        # every node with no value check
        # (kimi_parameters_ships_default_on_any_node_without_type_check),
        # so the mirror admits it on array/object nodes and never flags a
        # value/type mismatch either.
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"options": {"type": "array", "items": {"type": "string"},
                                        "default": []},
                            "o": {"type": "object",
                                  "properties": {"a": {"type": "string"}},
                                  "default": {"a": ["b", 3]}},
                            "flag": {"type": "boolean", "default": "not-a-bool"},
                            "d": {"type": "string", "default": 5}}}))

    def test_object_enum_is_red(self):
        # `enum` stays scalar-type-only: mfjs_keyword_allowed_for_type
        # admits it on string/number/integer nodes, so an object-node enum
        # is the same silent tool drop (InvalidKeywordValue).
        message = _contract_message(
            {"type": "object",
             "properties": {"o": {"type": "object",
                                  "properties": {"a": {"type": "string"}},
                                  "enum": ["x"]}}})
        self.assertIsNotNone(message)
        self.assertIn("not permitted on type \"object\"", message)
        self.assertIn("'enum'", message)

    def test_enum_value_type_mismatch_is_red(self):
        # A homogeneous scalar enum survives the strip, so the validator's
        # enum/type match still drops the tool on a mismatch (the mixed
        # ["a", 1] shape is stripped away before this check runs — see the
        # strip pins below).
        message = _contract_message(
            {"type": "object",
             "properties": {"e": {"type": "integer", "enum": ["a", "b"]}}})
        self.assertIsNotNone(message)
        self.assertIn('do not all match type "integer"', message)

    def test_scalar_const_is_red_by_deliberate_strictness(self):
        # Scalar `const` is the mirror's other disclosed strictness case:
        # the engine translates a scalar const through the const→enum
        # landing — type inference included; a bool/null const survives
        # only with a declared type once the translated enum is stripped,
        # and an object/array const fails closed
        # (UnsupportedConstLiteral). This guard does not replicate the
        # landing, so every const is red here — conservative, not an
        # engine-behavior claim (the union keywords get the same
        # treatment; see the module docstring).
        message = _contract_message(
            {"type": "object",
             "properties": {"kind": {"type": "string", "const": "var_handle"}}})
        self.assertIsNotNone(message)
        self.assertIn("unsupported keyword", message)
        self.assertIn("'const'", message)
        message = _contract_message(
            {"type": "object",
             "properties": {"shape": {"type": "object",
                                      "properties": {"a": {"type": "string"}},
                                      "const": {"nested": True}}}})
        self.assertIsNotNone(message)
        self.assertIn("unsupported keyword", message)
        self.assertIn("'const'", message)

    # ── Advisory-keyword strip pins (2026-11-05 document-precise rewrite):
    # the specification's field set has no title/$comment/$id and no bound
    # keywords, and the engine strips them from the wire before validation
    # instead of dropping the tool — so the mirror strips too (strip-then-
    # pass), and the remaining documented keywords are still validated. Each
    # of these was red under the pre-strip mirror that validated the
    # advisory keywords as if the document listed them.

    def test_mixed_kind_enum_is_stripped_and_green(self):
        # "并且不支持混合类型 (List 中的每个枚举值的类型必须相同，如不可以
        # str + int)": the enum is removed, the tool ships.
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"e": {"type": "string", "enum": ["a", 1]}}}))

    def test_non_scalar_enums_are_stripped_and_green(self):
        # bool/null/object/array values sit outside "float, int 和 str":
        # the keyword is removed (an unconstrained node stays shippable).
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {
                 "flag": {"type": "boolean", "enum": [False]},
                 "nullish": {"type": "null", "enum": [None]},
                 "obj": {"type": "object",
                         "properties": {"a": {"type": "string"}},
                         "enum": [{"a": 1}]},
                 "arr": {"type": "array", "items": {"type": "string"},
                         "enum": [["a"]]},
             }}))
        # An enum-only node keeps no type after the strip: MissingType,
        # exactly the baseline behavior — the strip never invents a type.
        message = _contract_message(
            {"type": "object", "properties": {"leaf": {"enum": ["a", 1]}}})
        self.assertIsNotNone(message)
        self.assertIn("empty schema node", message)

    def test_empty_enum_fails_closed(self):
        # An empty enum is vacuously homogeneous — all() over an empty
        # kind list — so the engine's strip deliberately KEEPS it and the
        # validator's non-empty check drops the whole tool
        # (kimi_parameters_empty_enum_fails_closed_in_the_validator):
        # stripping it would silently widen an unsatisfiable constraint
        # into "anything goes". The mirror keeps it too, and the walk's
        # non-empty check flags it; a non-array enum fails the same way
        # (a malformed keyword is a schema bug, not a simplification
        # opportunity).
        message = _contract_message(
            {"type": "object",
             "properties": {"empty": {"type": "string", "enum": []}}})
        self.assertIsNotNone(message)
        self.assertIn("enum must be a non-empty array", message)
        message = _contract_message(
            {"type": "object",
             "properties": {"malformed": {"type": "string", "enum": "a"}}})
        self.assertIsNotNone(message)
        self.assertIn("enum must be a non-empty array", message)

    def test_serde_kind_mix_enum_is_stripped_homogeneous_stays_green(self):
        # The homogeneity split follows serde kinds, not JSON values:
        # 1 (Integer) and 2.5 (Number) are different kinds and the enum is
        # stripped; [1, 2] and [0.5, 1.5] are homogeneous and survive into
        # the validator's own enum/type match. The integer typing is what
        # makes this pin bite: a Number-kind literal survives the number
        # matcher (1 is a JSON number) but fails the integer matcher
        # (2.5 is not integral), so a mirror that skips the strip flips
        # this fixture red instead of green.
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {
                 "mixed": {"type": "integer", "enum": [1, 2.5]},
                 "ints": {"type": "integer", "enum": [1, 2]},
                 "floats": {"type": "number", "enum": [0.5, 1.5]},
             }}))

    def test_non_finite_wire_literals_fail_closed(self):
        # Wire reality, not an MFJS rule: serde_json cannot parse a
        # tools/list payload carrying NaN/Infinity, so the request build
        # fails before the validator runs and the tool is gone on every
        # route. The kind-based enum strip classifies a non-finite float
        # as an unsupported kind, which used to STRIP it — green over a
        # schema no engine can ship. The scan covers every literal
        # position, not just enum: default is documented as Any and ships
        # verbatim, so a NaN default must red here too. The check runs on
        # the raw schema, before any strip, so removing it flips these
        # fixtures green.
        message = _contract_message(
            {"type": "object",
             "properties": {"n": {"type": "number", "enum": [1.5, float("nan")]}}})
        self.assertIsNotNone(message)
        self.assertIn("non-finite", message)
        message = _contract_message(
            {"type": "object",
             "properties": {"n": {"type": "integer", "enum": [1, float("inf")]}}})
        self.assertIsNotNone(message)
        self.assertIn("non-finite", message)
        # The same wire reality in a default — at the top level and at any
        # branch depth; the payload parse fails before schema validation
        # ever runs.
        message = _contract_message(
            {"type": "object",
             "properties": {"n": {"type": "number", "default": float("nan")}}})
        self.assertIsNotNone(message)
        self.assertIn("non-finite", message)
        message = _contract_message(
            {"type": "object",
             "properties": {"slides": {
                 "type": "array",
                 "items": {"type": "object",
                           "properties": {"k": {"type": "number",
                                                "default": float("inf")}}}}}})
        self.assertIsNotNone(message)
        self.assertIn("non-finite", message)
        # Finite values keep their normal strip/matcher path untouched.
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"n": {"type": "number", "enum": [1.5, 2.5]}}}))
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"n": {"type": "number", "default": 1.5}}}))

    def test_advisory_keywords_are_stripped_not_shipped(self):
        # The advisory set is exactly the three annotation keywords the
        # engine removes (title, $comment, $id); everything else on these
        # nodes is documented (enum/default/description) and still validated
        # after the strip.
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"s": {"type": "string", "default": "x", "enum": ["x"],
                                  "title": "S"},
                            "i": {"type": "integer", "default": 3, "enum": [3]},
                            "a": {"type": "array", "items": {"type": "string"}},
                            "b": {"type": "boolean", "default": False},
                            "c": {"type": "string", "$comment": "hint",
                                  "$id": "https://example.invalid/s"}}}))

    def test_inclusive_bounds_fail_closed_instead_of_being_stripped(self):
        # Since CodeWhale #176 the engine keeps the inclusive bound keywords
        # as real constraints and fails closed instead of stripping them
        # (kimi_parameters_rejects_bounds_instead_of_stripping_real_
        # constraints), so the mirror drops the whole tool here too — even a
        # well-formed bound, and a fortiori a malformed one (foreign type
        # placement, out-of-range literal, inverted range, explicit null).
        # Red under the pre-#176 mirror that stripped bounds as soft
        # constraints and shipped the tool.
        scalar_offenders = {"minLength": ("string", 1), "maxLength": ("string", 5),
                            "minimum": ("number", 1), "maximum": ("number", 5)}
        for keyword, (node_type, value) in scalar_offenders.items():
            schema = {"type": "object",
                      "properties": {"x": {"type": node_type, keyword: value}}}
            message = _contract_message(schema)
            self.assertIsNotNone(message, f"{keyword} must fail closed")
            self.assertIn("unsupported keyword", message)
        for keyword in ("minItems", "maxItems"):
            schema = {"type": "object",
                      "properties": {"x": {"type": "array",
                                           "items": {"type": "string"},
                                           keyword: 1}}}
            message = _contract_message(schema)
            self.assertIsNotNone(message, f"{keyword} must fail closed")
            self.assertIn("unsupported keyword", message)
        for malformed in ({"type": "string", "minLength": -1},
                          {"type": "number", "minimum": None}):
            schema = {"type": "object", "properties": {"x": malformed}}
            message = _contract_message(schema)
            self.assertIsNotNone(message, "a malformed bound fails closed too")
            self.assertIn("unsupported keyword", message)

    def test_malformed_annotation_is_stripped_and_description_still_checked(self):
        # Annotations are stripped wholesale (values included), so a
        # non-string title ships; description is a documented keyword and
        # its string typing still drops the tool.
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"x": {"type": "string", "title": 5}}}))
        message = _contract_message(
            {"type": "object",
             "properties": {"x": {"type": "string", "description": 5}}})
        self.assertIsNotNone(message)
        self.assertIn("description must be a string", message)

    def test_non_root_dollar_id_is_stripped_and_green(self):
        # The advisory strip removes $id at every position, so the old
        # "$defs/$id outside the root" red no longer fires for $id; only
        # $defs keeps a root-only rule.
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"x": {"$id": "https://example.invalid/x",
                                  "type": "string"}}}))

    def test_document_named_fail_closed_keywords_are_red(self):
        # The specification names these groups outright: format under the
        # annotation ban ("也不支持 format 格式注解字段"), exclusive bounds
        # under the complex-validation ban ("暂不支持如 exclusiveMinimum，
        # exclusiveMaximum，minContains, maxContains 等复杂校验定义");
        # pattern has no removal equivalent and fails closed with them.
        message = _contract_message(
            {"type": "object",
             "properties": {
                 "p": {"type": "string", "pattern": "^a"},
                 "f": {"type": "string", "format": "date-time"},
                 "e": {"type": "integer", "exclusiveMinimum": 0,
                       "exclusiveMaximum": 10},
             }})
        self.assertIsNotNone(message)
        for keyword in ("pattern", "format", "exclusiveMinimum",
                        "exclusiveMaximum"):
            self.assertIn(f"'{keyword}'", message)

    def test_min_max_contains_stay_red_not_stripped(self):
        # The same complex-validation clause names minContains/maxContains,
        # but unlike the bound keywords they have NO advisory-strip
        # equivalent in the engine — they fail closed on the whitelist.
        # Pin that placement: moving them into the advisory tuple would
        # turn this red green, and no other test would notice.
        for keyword in ("minContains", "maxContains"):
            message = _contract_message(
                {"type": "object",
                 "properties": {"a": {"type": "string", keyword: 1}}})
            self.assertIsNotNone(message)
            self.assertIn("unsupported keyword", message)
            self.assertIn(f"'{keyword}'", message)

    def test_dollar_schema_keyword_is_red(self):
        # Meta-Schemas are unsupported outright ("暂不支持 Meta-Schemas");
        # the closing clause fail-closes the keyword.
        message = _contract_message(
            {"type": "object",
             "properties": {
                 "x": {"type": "string",
                       "$schema": "https://json-schema.org/draft/2020-12/schema"}}})
        self.assertIsNotNone(message)
        self.assertIn("unsupported keyword", message)
        self.assertIn("$schema", message)

    def test_required_must_name_unique_declared_properties(self):
        message = _contract_message(
            {"type": "object",
             "properties": {"a": {"type": "string"}},
             "required": ["a", "ghost", "a"]})
        self.assertIsNotNone(message)
        self.assertIn("unique declared properties", message)

    def test_required_without_properties_is_red(self):
        # Still red under the bare-object injection: the engine would fully
        # repair this shape (inject "properties": {}, prune the dangling
        # "a" via prune_dangling_required, then drop the emptied required),
        # so the mirror is deliberately stricter here — a schema bug this
        # visible must be fixed at the source, not silently repaired.
        message = _contract_message({"type": "object", "required": ["a"]})
        self.assertIsNotNone(message)
        self.assertIn("required must name unique declared properties", message)

    def test_required_with_non_dict_properties_is_red(self):
        # The validate_mfjs_required order branch the flat fixture above
        # cannot reach: a required LIST beside a non-dict properties value
        # fails on "required requires a properties object" (distinct from
        # the properties-shape offender the same fixture also trips). The
        # assertion names that branch's own message, so muting it turns
        # this pin red even though the fixture stays red overall — the
        # branch cannot hide behind its co-offender.
        message = _contract_message(
            {"type": "object", "properties": None, "required": ["a"]})
        self.assertIsNotNone(message)
        self.assertIn("required requires a properties object", message)

    def test_properties_must_be_object_is_red(self):
        # A list at the properties keyword itself previously fell out of the
        # walker's isinstance-dict gate silently and passed — the validator
        # rejects the shape outright.
        message = _contract_message({"type": "object", "properties": []})
        self.assertIsNotNone(message)
        self.assertIn("properties must be an object", message)

    def test_additional_properties_must_be_bool_or_object_is_red(self):
        message = _contract_message({"type": "object", "additionalProperties": []})
        self.assertIsNotNone(message)
        self.assertIn("additionalProperties must be a boolean or a schema object", message)

    def test_root_defs_must_be_object_is_red(self):
        message = _contract_message({"type": "object", "$defs": []})
        self.assertIsNotNone(message)
        self.assertIn("$defs must be an object", message)

    def test_reserved_property_name_is_red(self):
        message = _contract_message(
            {"type": "object", "properties": {"anyOf": {"type": "string"}}})
        self.assertIsNotNone(message)
        self.assertIn("empty or reserved", message)

    def test_root_must_be_object_is_red(self):
        # validate_mfjs_parameters (RootMustBeObject): function parameters
        # are always a typed object on the constrained route.
        message = _contract_message({"type": "string"})
        self.assertIsNotNone(message)
        self.assertIn("root must be type \"object\"", message)

    def test_root_union_is_red(self):
        # The root rule also bans composition: even a sound all-object
        # anyOf on a typed object root — the shape xAI would admit under
        # #144 — is RootMustBeObject on the Moonshot route. The typed
        # root is what makes this pin bite the anyOf clause specifically:
        # without "type": "object" the no-type arm fires regardless, and
        # dropping the union clause from the root check would stay green.
        message = _contract_message(
            {"type": "object",
             "anyOf": [{"type": "object", "properties": {}},
                       {"type": "object", "properties": {}}]})
        self.assertIsNotNone(message)
        self.assertIn("root must be type \"object\"", message)

    # ── Explicit-null keyword values (round 8): the validator's keyword arms
    # are presence-aware (obj.get(k) + is_some), so a keyword explicitly
    # present with a null value is a present-and-invalid value — it never
    # reads as "keyword absent". A .get(...) is-not-None probe cannot tell
    # the two apart because JSON null is Python None.

    def test_null_properties_is_red(self):
        message = _contract_message(
            {"type": "object",
             "properties": {"inner": {"type": "object", "properties": None}}})
        self.assertIsNotNone(message)
        self.assertIn("properties must be an object", message)

    def test_null_additional_properties_is_red(self):
        message = _contract_message(
            {"type": "object",
             "properties": {"o": {"type": "object", "additionalProperties": None}}})
        self.assertIsNotNone(message)
        self.assertIn("additionalProperties must be a boolean or a schema object", message)

    def test_null_required_is_red(self):
        message = _contract_message(
            {"type": "object",
             "properties": {"o": {"type": "object",
                                  "properties": {"a": {"type": "string"}},
                                  "required": None}}})
        self.assertIsNotNone(message)
        self.assertIn("required must be a list", message)

    # (The round-8 null-bound pins moved into the strip block above: a
    # bound keyword is stripped before any value is validated, so an
    # explicit null inside an advisory keyword can no longer be red.)

    # ── Resource budgets (round 7, P2-3): ResourceLimitExceeded drops the
    # tool exactly like every other deviation, so each budget needs a red
    # pin and its boundary stays green.

    def test_anyof_branch_budget_is_enforced(self):
        # Budget aligned to the walle conf.go source default
        # (MaxAnyOfItems=500; source comparison, not a document clause,
        # 2026-11-05): 501 branches are red, 500 stay green.
        branches = [{"type": "string"}] * 501
        message = _contract_message({"type": "object", "properties": {"x": {"anyOf": branches}}})
        self.assertIsNotNone(message)
        self.assertIn("at most 500", message)
        self.assertIsNone(_contract_message(
            {"type": "object", "properties": {"x": {"anyOf": branches[:500]}}}))

    def test_anyof_items_of_typed_object_branches_with_required_is_green(self):
        # The per-layout mitigation shape (pptx slides.items, 2026-11-04):
        # an items anyOf whose branches are explicit type:object nodes with
        # their own properties and required. MFJS legalizes this union
        # (ValidateAnyOf), so the guard must stay green — the constrained
        # decoder reads each branch's required as the fields it must fill.
        # The resource budgets it rides are aligned to the walle conf.go
        # source defaults (source comparison, not a document clause,
        # 2026-11-05): 500 branches / 3000 properties / depth 30.
        branches = [
            {"type": "object",
             "properties": {"layout": {"type": "string", "enum": ["cover"]},
                            "title": {"type": "string"},
                            "subtitle": {"type": "string"}},
             "required": ["layout", "title"]},
            {"type": "object",
             "properties": {"layout": {"type": "string", "enum": ["bullets"]},
                            "title": {"type": "string"},
                            "bullets": {"type": "array", "items": {"type": "string"}}},
             "required": ["layout", "title", "bullets"]},
        ]
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"slides": {"type": "array", "items": {"anyOf": branches}}}}))

    def test_property_budget_accumulates_across_anyof_branches(self):
        # Branch-duplicated property names count toward the whole-document
        # properties budget (the validator's MfjsValidationState accumulates
        # across every node): 274 branches of eleven properties each exceed
        # the aligned 3000 budget (walle conf.go MaxTotalPropertiesKeysNum,
        # source comparison 2026-11-05) even though no single branch does.
        def branch(prefix):
            return {"type": "object",
                    "properties": {f"{prefix}{index}": {"type": "string"}
                                   for index in range(11)},
                    "required": [f"{prefix}0"]}
        message = _contract_message(
            {"type": "object",
             "properties": {"x": {"anyOf": [branch(f"b{i}_") for i in range(274)]}}})
        self.assertIsNotNone(message)
        self.assertIn("exceed the MFJS budget of 3000", message)
        # Ten properties per branch (2740 total, top-level property
        # included) stays inside the budget.
        def slim_branch(prefix):
            props = {f"{prefix}{index}": {"type": "string"} for index in range(10)}
            return {"type": "object", "properties": props,
                    "required": [f"{prefix}0"]}
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"x": {"anyOf": [slim_branch(f"b{i}_") for i in range(274)]}}}))

    def test_total_properties_budget_is_enforced(self):
        # Aligned to the walle conf.go source default
        # (MaxTotalPropertiesKeysNum=3000, source comparison 2026-11-05).
        def schema_with(count):
            return {"type": "object",
                    "properties": {f"p{index}": {"type": "string"}
                                   for index in range(count)}}
        message = _contract_message(schema_with(3001))
        self.assertIsNotNone(message)
        self.assertIn("exceed the MFJS budget of 3000", message)
        self.assertIsNone(_contract_message(schema_with(3000)))

    def test_property_depth_budget_is_enforced(self):
        # Aligned to the walle conf.go source default (MaxSchemaDepth=30,
        # source comparison 2026-11-05).
        def nested(depth):
            node = {"type": "string"}
            for _ in range(depth):
                node = {"type": "object", "properties": {"inner": node}}
            return node
        message = _contract_message(nested(31))
        self.assertIsNotNone(message)
        self.assertIn("nesting deeper than 30", message)
        self.assertIsNone(_contract_message(nested(30)))

    def test_structural_depth_budget_is_enforced(self):
        # The engine-local recursion guard (MFJS_MAX_STRUCTURAL_DEPTH=64,
        # mfjs_schema_can_terminate) bounds the whole document, not just
        # property nesting: an anyOf chain climbs it without ever touching
        # the property-depth budget, so this lane is the only way to reach
        # it — which is exactly why it gets its own boundary pin instead
        # of riding on the depth-30 case.
        def union_chain(depth):
            node = {"type": "object", "properties": {}}
            for _ in range(depth):
                node = {"anyOf": [node]}
            return {"type": "object", "properties": {"payload": node}}
        self.assertIsNone(_contract_message(union_chain(63)))
        message = _contract_message(union_chain(64))
        self.assertIsNotNone(message)
        self.assertIn("structural depth", message)

    def test_total_enum_budget_is_enforced(self):
        # Aligned to the walle conf.go source default (1000 total enum
        # values, source comparison 2026-11-05).
        enum = [f"v{index}" for index in range(1001)]
        message = _contract_message(
            {"type": "object", "properties": {"e": {"type": "string", "enum": enum}}})
        self.assertIsNotNone(message)
        self.assertIn("exceed the MFJS budget of 1000", message)
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"e": {"type": "string", "enum": enum[:1000]}}}))

    def test_enum_literal_length_budget_is_enforced(self):
        # validate_mfjs_enum's conditional budget: an enum with more than 250
        # entries may not carry more than 75000 combined literal bytes
        # (aligned to the walle conf.go source default, source comparison
        # 2026-11-05). 751 distinct 100-character values sit below the
        # 1000-value and 120000-byte caps, so only this budget rejects them.
        enum = [f"{index:03d}" + "x" * 97 for index in range(751)]
        message = _contract_message(
            {"type": "object", "properties": {"e": {"type": "string", "enum": enum}}})
        self.assertIsNotNone(message)
        self.assertIn("literal bytes", message)
        self.assertIn("above 250 entries at 75000", message)
        # Both sides of the length boundary at 251 entries: exactly 75000
        # (250 * 29 + 67750) stays green, one more byte goes red.
        def enum_at(last_len):
            values = ["x" * 29] * 250 + ["y" * last_len]
            return {"type": "object",
                    "properties": {"e": {"type": "string", "enum": values}}}
        self.assertIsNone(_contract_message(enum_at(67750)))
        message = _contract_message(enum_at(67751))
        self.assertIsNotNone(message)
        self.assertIn("literal bytes", message)

    def test_enum_length_budget_starts_above_the_entry_threshold(self):
        # 250 entries carry no aggregate literal cap; only the whole-schema
        # byte budget applies below the 251st entry.
        enum = ["x" * 100] * 250
        self.assertIsNone(_contract_message(
            {"type": "object", "properties": {"e": {"type": "string", "enum": enum}}}))

    def test_encoded_bytes_budget_is_enforced(self):
        # Hardcoded boundaries (120000/120001), not sizes derived from the
        # constant: a fixture sized from smoke._MFJS_MAX_SCHEMA_BYTES
        # tracks the constant and stays green under drift, red-proofing
        # nothing. Like every sibling budget pin, both sides are literal —
        # drifting the constant in either direction flips one arm red. If
        # the constant legitimately changes (close-out re-pin), update
        # these two literals with it.
        def schema_at(total):
            probe = json.dumps(
                {"type": "object",
                 "properties": {"d": {"type": "string", "description": ""}}},
                separators=(",", ":"), ensure_ascii=False).encode("utf-8")
            pad = total - len(probe)
            self.assertGreaterEqual(pad, 0, "boundary below fixed overhead")
            return {"type": "object",
                    "properties": {"d": {"type": "string",
                                         "description": "x" * pad}}}

        # No advisory keywords and no bare objects: the strips and the
        # injection are byte-neutral on this fixture, so the encoded size
        # is exactly the constructed size.
        self.assertIsNone(_contract_message(schema_at(120000)))
        message = _contract_message(schema_at(120001))
        self.assertIsNotNone(message)
        self.assertIn("over the MFJS budget of", message)

    def test_bare_object_is_green_with_injected_properties(self):
        # A bare {"type":"object"} node is legal: the engine injects an empty
        # "properties" map on it (inject_properties_on_bare_objects) and the
        # injected node passes the validator.
        self.assertIsNone(_contract_message(
            {"type": "object", "properties": {"o": {"type": "object"}},
             "additionalProperties": {"type": "object"}}))

    def test_bare_object_injection_counts_toward_byte_budget(self):
        # E19-class boundary (differential review M): the engine injects
        # "properties": {} on every bare type:object node (+16 encoded bytes
        # each) EARLY in the pipeline, and the later strips never remove the
        # injected key — so the bytes the validator counts include the
        # injection. A mirror that measured the un-injected encoding passed
        # a schema the engine rejects: 1000 bare objects fit 120000 bytes
        # raw (119,973) but encode to 135,973 injected — ResourceLimit-
        # Exceeded. The mirror must measure post-injection and go red here.
        props = {f"p{index:04d}": {"type": "object"} for index in range(1000)}
        props["pad"] = {"type": "string", "description": "x" * 93900}
        schema = {"type": "object", "properties": props}
        encoded = len(json.dumps(
            schema, separators=(",", ":"), ensure_ascii=False).encode("utf-8"))
        self.assertLess(encoded, smoke._MFJS_MAX_SCHEMA_BYTES,
                        "fixture must fit the byte budget un-injected")
        self.assertGreater(encoded + 16 * 1000, smoke._MFJS_MAX_SCHEMA_BYTES,
                           "fixture must exceed it once the injection is counted")
        # The 1001 properties stay inside the aligned 3000 budget, so the
        # byte budget is the only offender.
        message = _contract_message(schema)
        self.assertIsNotNone(message)
        self.assertIn("over the MFJS budget of", message)

    def test_typed_enum_and_leaf_nodes_are_green(self):
        self.assertIsNone(_contract_message(
            {"type": "object",
             "properties": {"e": {"type": "string", "enum": ["a", "b"]},
                            "s": {"type": "string"}},
             "additionalProperties": False}))

    def test_pinned_codewhale_gitlink_matches_registered_head(self):
        # Tripwire — CI-reproducible. The mirror ships against the pinned
        # review head, but the CI checkout uses submodules: false, so a
        # source-reading assertion would silently skip exactly where the
        # face must stay loud. The parent tree's CodeWhale gitlink is
        # readable without any submodule checkout, so pin it: any advance
        # of the pin turns this red until the mirror constants and these
        # notes are consciously reconciled with the new pinned face (the
        # 2026-11-24 T11 close-out re-pin is the working example: it
        # flipped the interim notes in the guard header, the contract
        # doc, and the pptx schema comment, and re-blessed the source
        # assertions in test_pinned_engine_source_face_matches_mirror on
        # a populated tree).
        try:
            pinned = subprocess.run(
                ["git", "-C", str(ROOT), "rev-parse", "HEAD:CodeWhale"],
                capture_output=True, text=True, check=True,
            ).stdout.strip()
        except (subprocess.CalledProcessError, OSError) as exc:
            self.fail(f"cannot read the CodeWhale gitlink (the tripwire "
                      f"needs the parent tree): {exc}")
        self.assertEqual(
            pinned, _PINNED_CODEWHALE_GITLINK,
            "the CodeWhale pin advanced — reconcile the mirror constants "
            "with the new pinned face, flip these notes, and re-bless "
            "this gitlink pin")

    def test_contract_smoke_help_flag_exits_fast(self):
        # The smoke script must parse arguments before main() so -h/--help
        # is a side-effect-free exit 0 and an unknown flag exits 2; the
        # pre-fix shape booted every bundled MCP server before argparse
        # reported usage. The ordering faces, not the wall clock, carry
        # this pin: a regression that re-hides parse_args behind main()
        # runs the whole contract matrix first, so --help stdout begins
        # with the matrix's ✅ check lines (usage printed last) and an
        # unknown flag prints them before argparse's stderr error — both
        # red regardless of machine speed (the 30s timeout alone did NOT
        # fire on a machine that boots the matrix in ~26s; measured in
        # the round-8 review). The tight timeout is only a backstop; the
        # fixed --help path costs one interpreter start.
        for argv, expected_exit in ((["--help"], 0), (["--no-such-flag"], 2)):
            try:
                probe = subprocess.run(
                    [sys.executable, str(SMOKE), *argv],
                    capture_output=True, text=True, timeout=10,
                )
            except subprocess.TimeoutExpired as exc:
                self.fail(f"contract smoke did not exit fast on {argv}: {exc}")
            self.assertEqual(
                probe.returncode, expected_exit,
                f"{argv} must exit {expected_exit}, got {probe.returncode} "
                f"(stderr head: {probe.stderr[:200]})")
            if argv == ["--help"]:
                self.assertTrue(
                    probe.stdout.lstrip().startswith("usage:"),
                    "--help stdout must begin with the argparse usage; got "
                    f"head {probe.stdout[:120]!r} — matrix output ahead of "
                    "the usage means parse_args no longer short-circuits")
            else:
                self.assertEqual(
                    probe.stdout, "",
                    "an unknown flag must exit via argparse before any "
                    f"matrix output; stdout head: {probe.stdout[:120]!r}")

    @unittest.skipIf(
        not (ROOT / "CodeWhale/crates/tui/src/tools/schema_sanitize.rs").exists(),
        "pinned CodeWhale tree not populated (cannot read schema_sanitize.rs)")
    def test_pinned_engine_source_face_matches_mirror(self):
        # Tripwire layer 2 — the deeper source-content face, readable only
        # on a populated submodule tree. Local runs get it; CI (submodules:
        # false) skips this layer and relies on the gitlink pin above,
        # which fires on the same event: any advance of the pin. The
        # assertions pin the shipped T11 face the mirror mirrors (the
        # 2026-11-24 re-bless flipped them from the pre-T11 tripwire).
        source = (ROOT / "CodeWhale/crates/tui/src/tools/schema_sanitize.rs"
                  ).read_text(encoding="utf-8")
        self.assertIn(
            "MFJS_MAX_ANY_OF_ITEMS: usize = 500", source,
            "the pinned engine's anyOf cap changed — reconcile the mirror "
            "constants with the new pinned face and update this tripwire")
        self.assertIn(
            "fn strip_mfjs_advisory_keywords(", source,
            "the pinned engine lost the T11 advisory strip — reconcile the "
            "mirror constants with the new pinned face and update this "
            "tripwire")
        self.assertIn(
            "fn remove_empty_mfjs_items_schemas(", source,
            "the pinned engine lost the empty-items repair — reconcile the "
            "mirror constants with the new pinned face and update this "
            "tripwire")
        # Wiring needles: the repairs must stay called in the sanitizer
        # walk, not merely defined — a bare fn name survives unwiring.
        self.assertIn(
            "strip_mfjs_advisory_keywords(parameters);", source,
            "the pinned engine no longer wires the advisory strip into the "
            "sanitizer walk — reconcile the mirror with the new pinned "
            "face and update this tripwire")
        self.assertIn(
            "remove_empty_mfjs_items_schemas(parameters);", source,
            "the pinned engine no longer wires the empty-items repair into "
            "the sanitizer walk — reconcile the mirror with the new pinned "
            "face and update this tripwire")
        # Scalar const→enum face: the detection helper and the fail-closed
        # variant for non-scalar consts (bool/null/object/array). The fn
        # needles end in "(" so a suffix-preserving rename
        # (…_renamed) cannot ride the substring tolerance.
        self.assertIn(
            "fn is_mfjs_scalar_const(", source,
            "the pinned engine lost the scalar const→enum detection — "
            "reconcile the mirror constants with the new pinned face and "
            "update this tripwire")
        self.assertIn(
            "UnsupportedConstLiteral", source,
            "the pinned engine lost the fail-closed const variant — "
            "reconcile the mirror constants with the new pinned face and "
            "update this tripwire")

    @unittest.skipIf(pptx_schema is None, "python-pptx not installed (cannot load the pptx server schema)")
    def test_real_pptx_schema_is_green(self):
        self.assertIsNone(_contract_message(pptx_schema))

    @unittest.skipIf(pptx_schema is None, "python-pptx not installed (cannot load the pptx server schema)")
    def test_real_pptx_schema_items_is_per_layout_anyof(self):
        # The 2026-11-04 mitigation shape: slides.items is an anyOf union of
        # exactly one explicit type:object branch per layout. A regression
        # to the flat single-object items (whose required was only layout,
        # so constrained decoding dropped every content field) must turn
        # red here.
        slides = pptx_schema["properties"]["slides"]
        self.assertEqual(slides.get("type"), "array")
        items = slides.get("items")
        self.assertIsInstance(items, dict)
        self.assertNotIn("type", items,
                         "anyOf must not share its level with type (MFJS InvalidKeywordValue)")
        branches = items.get("anyOf")
        self.assertIsInstance(branches, list)
        self.assertEqual(len(branches), 10,
                         "one branch per layout; the count is the layout set, "
                         "not the budget boundary (500, the shipped T11 cap)")
        layouts = []
        for index, branch in enumerate(branches):
            self.assertEqual(branch.get("type"), "object",
                             f"branch {index} must be an explicit type:object")
            props = branch.get("properties")
            required = branch.get("required")
            self.assertIsInstance(props, dict)
            self.assertIsInstance(required, list)
            self.assertTrue(required, f"branch {index} must declare required")
            self.assertTrue(set(required) <= set(props),
                            f"branch {index} required must name declared properties")
            enum = props.get("layout", {}).get("enum")
            self.assertEqual(len(enum), 1,
                             f"branch {index} layout enum must be a single value")
            layouts.append(enum[0])
        self.assertEqual(sorted(layouts),
                         sorted(["cover", "agenda", "section", "bullets", "two_col",
                                 "kpi", "chart", "table", "image", "end"]))

    @unittest.skipIf(pptx_schema is None, "python-pptx not installed (cannot load the pptx server schema)")
    def test_real_pptx_schema_anyof_budgets_measured(self):
        # The union duplicates layout/title across its 10 branches, so the
        # whole-document properties total is what the budget sees. Measure
        # it with the guard's own pipeline (the strips, the bare-object
        # injection, then _MfjsBudget + _walk_tool_schema — the exact
        # accumulation the validator's MfjsValidationState performs) so
        # the measurement can never drift from the counting rule: at the
        # 2026-11-04 shape it is 47 of the aligned 3000 (walle conf.go
        # source default, 2026-11-05) — the binding constraint on the
        # union is the layout count, not any budget; this pin stays as
        # the drift guard, not silent growth.
        wire_schema = smoke._strip_mfjs_unsupported_enum_values(
            smoke._strip_mfjs_advisory_keywords(pptx_schema))
        smoke._inject_properties_on_bare_objects(wire_schema)
        budget = smoke._MfjsBudget(wire_schema)
        offenders = []
        smoke._walk_tool_schema(wire_schema, "make_pptx", offenders,
                                is_root=True, budget=budget)
        self.assertEqual(offenders, [],
                         "real pptx schema must stay green through the guard pipeline")
        total = budget.total_properties
        self.assertLessEqual(total, smoke._MFJS_MAX_TOTAL_PROPERTIES,
                             f"pptx schema holds {total} properties — over budget; "
                             "merge branches or widen deliberately")


if __name__ == "__main__":
    unittest.main()
