// Fails unless package-lock.json pins arlocal to the version and npm integrity the workflow
// records (DECENTRAL_ARLOCAL_VERSION, DECENTRAL_ARLOCAL_INTEGRITY; phase 6, decision C21), and
// every package without an npm integrity is a known git dependency locked to its commit.
// `npm ci` then checks every package against its lockfile integrity.
const lock = require("./package-lock.json");

// Git dependencies npm cannot record an integrity for, by their locked commit (design.md, C21).
const GIT_PINNED = {
  "node_modules/avsc":
    "git+ssh://git@github.com/Irys-xyz/avsc.git#a730cc8018b79e114b6a3381bbb57760a24c6cef",
};

function fail(message) {
  console.error(message);
  process.exit(1);
}

const pkg = lock.packages["node_modules/arlocal"];
const version = process.env.DECENTRAL_ARLOCAL_VERSION;
const integrity = process.env.DECENTRAL_ARLOCAL_INTEGRITY;
if (!version || !integrity) {
  fail("DECENTRAL_ARLOCAL_VERSION and DECENTRAL_ARLOCAL_INTEGRITY must be set");
}
if (!pkg || pkg.version !== version || pkg.integrity !== integrity) {
  fail(`the lockfile pins arlocal ${pkg && pkg.version} ${pkg && pkg.integrity}`);
}

const unchecked = Object.entries(lock.packages).filter(
  ([path, entry]) => path !== "" && !entry.link && !entry.integrity,
);
for (const [path, entry] of unchecked) {
  if (GIT_PINNED[path] !== entry.resolved) {
    fail(`${path} has no integrity and is not a known commit-pinned git dependency`);
  }
}
console.log(`arlocal ${version} pinned by ${integrity}; git dependencies pinned by commit: ${unchecked.length}`);
