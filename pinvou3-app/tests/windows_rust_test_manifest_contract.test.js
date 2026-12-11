#!/usr/bin/env node
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const buildScript = fs.readFileSync(
  path.join(__dirname, "..", "src-tauri", "build.rs"),
  "utf8",
);
const rustLib = fs.readFileSync(
  path.join(__dirname, "..", "src-tauri", "src", "lib.rs"),
  "utf8",
);
const cargoManifest = fs.readFileSync(
  path.join(__dirname, "..", "src-tauri", "Cargo.toml"),
  "utf8",
);

// tauri-build 2.8 links the Common Controls manifest resource into EVERY
// artifact via embed-resource's compile_for_everything (a bare
// cargo:rustc-link-arg, covering test harnesses too). The pre-2.8 workaround
// — archiving OUT_DIR/resource.lib into pinvou3_lib_test_resource.lib behind a
// cfg(test) #[link(+whole-archive)] — would put a SECOND resource object on
// the test link line, which lld-link rejects ("more than one resource obj
// file not allowed"). The contract now pins the ABSENCE of the workaround and
// the presence of the explanatory note, so a future upgrade cannot silently
// reintroduce the duplicate (and a downgrade below tauri-build 2.8 must
// consciously restore the old workaround plus this contract flip).

assert.doesNotMatch(
  buildScript,
  /pinvou3_lib_test_resource/,
  "the archived test-resource workaround must stay gone: tauri-build 2.8 already links the resource into test harnesses",
);
assert.doesNotMatch(
  buildScript,
  /\.join\("resource\.lib"\)/,
  "build.rs must not touch the generated resource.lib",
);
assert.doesNotMatch(
  buildScript,
  /cc::windows_registry::find_tool/,
  "the lib.exe archiver is gone; the cc build-dependency was dropped with it",
);
assert.match(
  buildScript,
  /compile_for_everything/,
  "build.rs must document that tauri-build 2.8 supplies the resource to every target",
);
assert.ok(
  buildScript.indexOf("tauri_build::build();") < buildScript.indexOf("compile_for_everything"),
  "the resource note belongs after the tauri-build invocation it describes",
);
// The section scan stops at the next section header so a `[` inside a value
// (e.g. `features = []`) cannot hide a cc line further down the same section.
// A missing header must fail loudly instead of slicing a vacuous 1-char
// string that the doesNotMatch below would pass.
const buildDependenciesStart = cargoManifest.indexOf("[build-dependencies]");
assert.notEqual(
  buildDependenciesStart,
  -1,
  "[build-dependencies] must stay declared: tauri-build drives the compile",
);
const buildDependencies = cargoManifest.slice(
  buildDependenciesStart,
  cargoManifest.indexOf("\n[", buildDependenciesStart + 1),
);
assert.doesNotMatch(
  buildDependencies,
  /\bcc\s*=/,
  "the cc build-dependency is unused since the archiver was removed",
);

// Shape-level guard: any cfg(test...) attribute immediately followed by a
// #[link(...)] attribute is the workaround's silhouette, whatever the
// resource crate ends up being renamed to.
assert.doesNotMatch(
  rustLib,
  /#\[cfg\([^\n]*\btest\b[^\n]*\)\]\s*\n?\s*#\[link\(/,
  "lib.rs must not re-link the test resource; tauri-build 2.8 covers the harness",
);
assert.doesNotMatch(
  rustLib,
  /pinvou3_lib_test_resource/,
  "the #[link(name = pinvou3_lib_test_resource)] attribute must stay gone",
);

console.log("windows Rust test manifest contract tests passed");
