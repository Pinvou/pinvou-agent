// Desktop STATE_SLICE_FIELDS parser — the single source of truth for the
// domain contract tests. The web-side contract tests used to hand-copy the
// key set (a one-way lock: a desktop field addition that missed the web
// copy stayed invisible to the tests); now both the web and desktop sides
// take their expected values from the parse result here. The registry is
// consolidated into shared/bridge-shared-helpers.js (one copy per lane) and
// this module reads that same constant.
// Tokens come from the TypeScript scanner with trivia skipped, so
// commented-out domains vanish from the parsed set exactly as they vanish
// at runtime; a // or /* inside a string is part of a string token and is
// never mis-dropped, and single- and double-quoted keys and field strings
// are supported alike.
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
