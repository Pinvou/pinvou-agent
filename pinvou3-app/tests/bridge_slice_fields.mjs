// 桌面 STATE_SLICE_FIELDS 解析器——域契约测试的单一真相源。
// 此前 web 侧契约测试手抄键集（单向锁：桌面加字段漏改 web
// 时测试看不见），现在 web/desktop 两侧都从这里的解析结果取期望值。
// 注册表收敛到 shared/bridge-shared-helpers.js（两 lane 一份），
// 这里读取同一份常量。
// 用 TypeScript scanner 取非 trivia token：注释（trivia）天然被跳过，
// 所以注释掉的域与运行时一致消失；字符串内的 // 或 /* 属于字符串 token，
// 不会被误删，单引号/双引号 key 与字段串同样支持。
import assert from 'node:assert/strict';
import ts from 'typescript';

export function parseSliceFields(source) {
  const scanner = ts.createScanner(ts.ScriptTarget.Latest, true, ts.LanguageVariant.Standard, source);
  const tokens = [];
  for (let kind = scanner.scan(); kind !== ts.SyntaxKind.EndOfFileToken; kind = scanner.scan()) {
    const isWord = kind === ts.SyntaxKind.Identifier || kind === ts.SyntaxKind.StringLiteral;
    tokens.push({ kind, value: isWord ? scanner.getTokenValue() : undefined });
  }

  const declIndex = tokens.findIndex((token, index) =>
    token.kind === ts.SyntaxKind.ConstKeyword &&
    tokens[index + 1]?.value === 'STATE_SLICE_FIELDS' &&
    tokens[index + 2]?.kind === ts.SyntaxKind.EqualsToken,
  );
  assert.ok(declIndex >= 0, 'STATE_SLICE_FIELDS not found in shared/bridge-shared-helpers.js');
  assert.equal(tokens[declIndex + 3]?.kind, ts.SyntaxKind.OpenBraceToken, 'STATE_SLICE_FIELDS must be an object literal');

  const domains = {};
  let index = declIndex + 4;
  for (; index < tokens.length && tokens[index].kind !== ts.SyntaxKind.CloseBraceToken; index += 1) {
    const token = tokens[index];
    if (token.kind === ts.SyntaxKind.CommaToken || token.kind === ts.SyntaxKind.SemicolonToken) continue;
    assert.ok(
      token.kind === ts.SyntaxKind.Identifier || token.kind === ts.SyntaxKind.StringLiteral,
      'STATE_SLICE_FIELDS entry key must be an identifier or string literal',
    );
    assert.equal(tokens[index + 1]?.kind, ts.SyntaxKind.ColonToken, 'STATE_SLICE_FIELDS entry key must be followed by :');
    assert.equal(tokens[index + 2]?.kind, ts.SyntaxKind.OpenBracketToken, 'STATE_SLICE_FIELDS entry value must be an array literal');
    const fields = [];
    index += 3;
    for (; index < tokens.length && tokens[index].kind !== ts.SyntaxKind.CloseBracketToken; index += 1) {
      if (tokens[index].kind === ts.SyntaxKind.CommaToken) continue;
      assert.ok(
        tokens[index].kind === ts.SyntaxKind.StringLiteral || tokens[index].kind === ts.SyntaxKind.Identifier,
        'STATE_SLICE_FIELDS field must be a string literal',
      );
      fields.push(tokens[index].value);
    }
    domains[token.value] = fields;
  }
  assert.equal(tokens[index]?.kind, ts.SyntaxKind.CloseBraceToken, 'STATE_SLICE_FIELDS object literal was not closed');
  return domains;
}
