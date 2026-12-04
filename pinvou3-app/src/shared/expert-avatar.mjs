export const EXPERT_AVATAR_COUNT = 50;

export function expertAvatarSrc(seed) {
  let hash = 0;
  const text = String(seed || '');
  for (let index = 0; index < text.length; index += 1) {
    // charCodeAt (UTF-16 units) keeps byte-parity with the tree this port
    // came from; codePointAt would change existing avatar colors there and
    // here for non-BMP persona names (round-5 review: the open-tree
    // pre-image used codePointAt — accepted divergence, deterministic).
      // eslint-disable-next-line unicorn/prefer-code-point
      hash = (hash * 31 + text.charCodeAt(index)) >>> 0;
  }
  const number = (hash % EXPERT_AVATAR_COUNT) + 1;
  return `avatars/avatar-${String(number).padStart(2, '0')}.svg`;
}
