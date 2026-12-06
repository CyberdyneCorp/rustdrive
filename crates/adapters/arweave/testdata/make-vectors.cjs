// Writes vectors.json: ANS-104 data items, deep hashes, layer-1 merkle roots and a signed
// layer-1 transaction, all produced by the reference JavaScript implementations (arbundles
// 0.6.23 and arweave-js 1.15.7, the versions tests/arweave/package-lock.json pins).
//
//   node crates/adapters/arweave/testdata/make-vectors.cjs <node_modules dir> > vectors.json
//
// The Rust tests (src/vectors_tests.rs) rebuild every value and check every signature.
// test-wallet.json is a throwaway key made for these tests; it holds no funds anywhere.
"use strict";

const path = require("path");
const fs = require("fs");

const modules = path.resolve(process.argv[2] || ".compat/arlocal/node_modules");
const req = (name) => require(path.join(modules, name));
const { createData, signers } = req("arbundles");
const { ArweaveSigner } = signers;
const { getSignatureData } = req("arbundles/src/ar-data-base");
const { deepHash } = req("arbundles/src/deepHash");
const Arweave = req("arweave");
const merkle = req("arweave/node/lib/merkle");

const jwk = JSON.parse(fs.readFileSync(path.join(__dirname, "test-wallet.json"), "utf8"));
const b64url = (buf) => Buffer.from(buf).toString("base64url");

/** Byte i is i % 251: the same pattern the Rust tests generate. */
function pattern(len) {
  const out = Buffer.alloc(len);
  for (let i = 0; i < len; i++) out[i] = i % 251;
  return out;
}

const itemCases = [
  {
    name: "tags-and-data",
    tags: [
      { name: "Content-Type", value: "application/octet-stream" },
      { name: "App-Name", value: "Rustdrive" },
      { name: "Encrypted", value: "true" },
    ],
    data: 300,
  },
  { name: "no-tags", tags: [], data: 17 },
  { name: "empty-data", tags: [{ name: "Type", value: "proof-of-existence" }], data: 0 },
  {
    name: "anchor-and-target",
    tags: [{ name: "Unicode", value: "café ✓" }],
    data: 5000,
    anchor: "rustdrive-anchor-0123456789abcde",
    target: b64url(Buffer.alloc(32, 7)),
  },
];

async function items(signer) {
  const out = [];
  for (const c of itemCases) {
    const item = createData(pattern(c.data), signer, {
      tags: c.tags,
      anchor: c.anchor,
      target: c.target,
    });
    await item.sign(signer);
    out.push({
      name: c.name,
      tags: c.tags,
      dataLen: c.data,
      anchor: c.anchor || null,
      target: c.target || null,
      rawTags: Buffer.from(item.rawTags).toString("hex"),
      signatureData: b64url(await getSignatureData(item)),
      id: item.id,
      binary: item.getRaw().toString("base64"),
    });
  }
  return out;
}

async function deepHashes() {
  const enc = (s) => Buffer.from(s, "utf8");
  const cases = [
    { name: "empty-blob", chunk: Buffer.alloc(0) },
    { name: "blob", chunk: enc("rustdrive") },
    { name: "empty-list", chunk: [] },
    { name: "nested", chunk: [enc("a"), [enc("b"), enc("cd")], [], pattern(1000)] },
  ];
  const out = [];
  for (const c of cases) {
    out.push({ name: c.name, hash: b64url(await deepHash(c.chunk)) });
  }
  return out;
}

async function merkleRoots() {
  const sizes = [1, 1000, 262144, 262145, 262144 + 32767, 524288, 600000, 1048576 + 5];
  const out = [];
  for (const size of sizes) {
    const chunks = await merkle.generateTransactionChunks(pattern(size));
    out.push({
      size,
      dataRoot: b64url(chunks.data_root),
      chunks: chunks.chunks.map((c) => [c.minByteRange, c.maxByteRange]),
      proofs: chunks.proofs.map((p) => ({ offset: p.offset, proof: b64url(p.proof) })),
    });
  }
  return out;
}

async function transaction() {
  const arweave = Arweave.init({});
  const tx = await arweave.createTransaction(
    { data: pattern(300000), last_tx: "", reward: "123456" },
    jwk,
  );
  tx.addTag("Bundle-Format", "binary");
  tx.addTag("Bundle-Version", "2.0.0");
  await arweave.transactions.sign(tx, jwk);
  return {
    dataSize: tx.data_size,
    dataRoot: tx.data_root,
    reward: tx.reward,
    lastTx: tx.last_tx,
    tags: [
      { name: "Bundle-Format", value: "binary" },
      { name: "Bundle-Version", value: "2.0.0" },
    ],
    signatureData: b64url(await tx.getSignatureData()),
    signature: tx.signature,
    id: tx.id,
  };
}

async function main() {
  const signer = new ArweaveSigner(jwk);
  const vectors = {
    source: "arbundles 0.6.23, arweave 1.15.7",
    address: b64url(require("crypto").createHash("sha256").update(Buffer.from(jwk.n, "base64url")).digest()),
    items: await items(signer),
    deepHashes: await deepHashes(),
    merkle: await merkleRoots(),
    transaction: await transaction(),
  };
  process.stdout.write(JSON.stringify(vectors, null, 1) + "\n");
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
