import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

function source(relativePath) {
  return readFileSync(new URL(`../${relativePath}`, import.meta.url), 'utf8');
}

const selectedPetRust = source('src-tauri/src/features/pet/selected_pet.rs');
const petCommands = source('src-tauri/src/app/commands/pet.rs');
const rustLib = source('src-tauri/src/lib.rs');
const bridge = source('src/platform/tauri/bridge.js') + source('src/platform/tauri/bridge/settings.js')
  // setSelectedPet 实现已随 dead-code dedup 移入共享 payload，结构 pin 需一并纳入。
  + source('src/shared/bridge-shared-helpers.js');
const petWindow = source('src/features/pet/PetWindow.jsx');
const manifest = JSON.parse(source('src/features/pet/pet-manifest.json'));

const builtinIdsDeclaration = selectedPetRust.match(
  /const\s+BUILTIN_PET_IDS\s*:\s*\[&str;\s*\d+\]\s*=\s*\[([^\]]*)\]/s,
);
assert.ok(builtinIdsDeclaration, 'Rust must declare BUILTIN_PET_IDS');
const rustBuiltinIds = Array.from(
  builtinIdsDeclaration[1].matchAll(/"([^"]+)"/g),
  (match) => match[1],
);
const manifestIds = manifest.map((pet) => pet.id);
assert.deepEqual(
  rustBuiltinIds,
  manifestIds,
  'Rust selected-pet whitelist order must exactly equal the visible manifest order',
);
assert.deepEqual(manifestIds, ['lingling', 'langlang', 'ace-taffy']);

assert.match(
  petCommands,
  /sync_command_passthrough!\(\s*selected_pet_domain,\s*get_selected_pet/,
);
assert.match(
  petCommands,
  /sync_command_passthrough!\(\s*selected_pet_domain,\s*set_selected_pet/,
);
assert.match(rustLib, /commands::pet::get_selected_pet/);
assert.match(rustLib, /commands::pet::set_selected_pet/);
assert.match(selectedPetRust, /["']pet:selected_changed["']/);
assert.match(bridge, /["']pet:selected_changed["']/);

assert.match(bridge, /selectedPet:\s*["']lingling["']/);
assert.match(bridge, /listen\(["']pet:selected_changed["']/);
assert.match(bridge, /async function setSelectedPet\(id\)/);
assert.match(bridge, /invoke\(["']set_selected_pet["'],\s*\{\s*(id:\s*id|id)\s*\}\)/);
// 修复合并损伤的 lint 清理把 host 侧 `setSelectedPet: setSelectedPet` 键值映射
// 改为 const 解包 + settings 域对象简写（同一 settingsFeature 来源，暴露的
// bridge.settings.setSelectedPet 不变），锚点随之重锚到解包行与域内简写。
assert.match(bridge, /const setSelectedPet = settingsFeature\.setSelectedPet;/);
assert.match(bridge, /settings: \{\s*setSelectedPet,/);
assert.match(
  bridge,
  /publishSettings\(state,\s*Object\.assign\(\{\},\s*state\.settings,\s*\{\s*pet:\s*Object\.assign\(\{\},\s*state\.settings\.pet\s*\|\|\s*\{\}/,
);
assert.doesNotMatch(
  bridge,
  /state\.settings\.pet\s*=\s*\{\s*enabled\s*:/,
  'pet:enabled_changed must preserve the other pet settings fields',
);

assert.match(petWindow, /listen\(["']pet:selected_changed["']/);
assert.match(petWindow, /invoke\(["']get_selected_pet["']/);

console.log('pet selector contract tests passed');
