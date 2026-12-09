// Verifies data items and bundles the Rust adapter wrote, with arbundles' own verifier.
//
//   node verify-items.cjs <node_modules dir> item:<file> bundle:<file> ...
//
// Prints one JSON line per argument: {"file", "valid", "ids", "tags"}. Exits 1 if any is
// invalid. Run by the `arlocal_data_items_verify_with_arbundles` test.
"use strict";

const path = require("path");
const fs = require("fs");

const modules = path.resolve(process.argv[2]);
const { DataItem, Bundle } = require(path.join(modules, "arbundles"));

async function verifyItem(buffer) {
  const item = new DataItem(buffer);
  const valid = await DataItem.verify(buffer);
  return { valid, ids: [item.id], tags: [item.tags] };
}

async function verifyBundle(buffer) {
  const bundle = new Bundle(buffer);
  const items = bundle.items;
  const headerIds = bundle.getIds();
  let valid = (await bundle.verify()) && items.length === headerIds.length;
  for (let i = 0; i < items.length; i++) {
    valid = valid && items[i].id === headerIds[i] && (await DataItem.verify(items[i].getRaw()));
  }
  return { valid, ids: headerIds, tags: items.map((item) => item.tags) };
}

async function main() {
  let ok = true;
  for (const arg of process.argv.slice(3)) {
    const [kind, file] = [arg.slice(0, arg.indexOf(":")), arg.slice(arg.indexOf(":") + 1)];
    const buffer = fs.readFileSync(file);
    const result = kind === "bundle" ? await verifyBundle(buffer) : await verifyItem(buffer);
    ok = ok && result.valid;
    process.stdout.write(JSON.stringify({ file, ...result }) + "\n");
  }
  process.exit(ok ? 0 : 1);
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
