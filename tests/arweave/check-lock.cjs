// Fails unless package-lock.json pins arlocal to the version and npm integrity the workflow
// records (DECENTRAL_ARLOCAL_VERSION, DECENTRAL_ARLOCAL_INTEGRITY; phase 6, decision C21).
// `npm ci` then checks every package against its lockfile integrity.
const lock = require("./package-lock.json");

const pkg = lock.packages["node_modules/arlocal"];
const version = process.env.DECENTRAL_ARLOCAL_VERSION;
const integrity = process.env.DECENTRAL_ARLOCAL_INTEGRITY;
if (!version || !integrity) {
  console.error("DECENTRAL_ARLOCAL_VERSION and DECENTRAL_ARLOCAL_INTEGRITY must be set");
  process.exit(1);
}
if (!pkg || pkg.version !== version || pkg.integrity !== integrity) {
  console.error(`the lockfile pins arlocal ${pkg && pkg.version} ${pkg && pkg.integrity}`);
  process.exit(1);
}
console.log(`arlocal ${version} pinned by ${integrity}`);
