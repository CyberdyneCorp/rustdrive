// Upload bodies: one random body per virtual user, whose first 8 bytes change on every
// iteration, so the tenant's deduplication never folds two uploads into one blob.

import crypto from 'k6/crypto';

// A function giving the body of each iteration, `kib` KiB long. Call it in the init context.
export function freshBody(kib) {
  const body = new Uint8Array(crypto.randomBytes(kib * 1024));
  return (iteration) => {
    let value = iteration;
    for (let i = 0; i < 8; i += 1) {
      body[i] = value & 0xff;
      value = Math.floor(value / 256);
    }
    return body.buffer;
  };
}
