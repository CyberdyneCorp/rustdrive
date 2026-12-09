//! The builder against Kubo (task 1.4): CIDs recorded from the pinned Kubo CLI
//! (`ipfs add --only-hash --cid-version=1 --raw-leaves -Q`, v0.43.2) for generated fixtures,
//! any split of the input giving the same CID, bounded memory on a 1 GiB stream, and in CI the
//! CLI itself (`ipfs_kubo_unixfs_matches_the_cli`).
//!
//! Fixtures are generated at test time from a fixed LCG, never committed; the CI test writes
//! them under `.compat/` (outside `target/`) for the CLI to read.

use std::io::Write as _;
use std::path::PathBuf;

use super::*;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const CHUNK: u64 = 256 * KIB;

/// Size and Kubo's CID of every fixture. 400 chunks (100 MiB) make two tree levels; 174
/// chunks fill one node exactly and one more byte needs a second level.
const FIXTURES: [(u64, &str); 10] = [
    (
        0,
        "bafkreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku",
    ),
    (
        1,
        "bafkreihhvqdymzuob7ypak3cxucpix7wg36yfw3dweiemaojoxoaaxz2m4",
    ),
    (
        KIB,
        "bafkreihr23xudlrl3gu27baqs4xnru6wq224w7evt3d5iiyi5dy4zww6we",
    ),
    (
        CHUNK,
        "bafkreiagtj4x5fkfdfg2hnsmeldmmpf2l6r5zjwa6egmpa2weff7lkvfmm",
    ),
    (
        CHUNK + 1,
        "bafybeibtuhlqzfvpuwy75n3xrpzaxxjip3qy6skbyaf6oncmqnbrgi7pnm",
    ),
    (
        MIB,
        "bafybeicbkdupg5w7dppcrtrjz5lipdeftqu4o3m2b6r5bpfnsegsvl3ksy",
    ),
    (
        174 * CHUNK,
        "bafybeifhgnyvotfchzdnkgr4svr6c3vd2si7yomep22vqshu3jduinqdxi",
    ),
    (
        174 * CHUNK + 1,
        "bafybeidswppgr5lchxigajldhguvn64jtr5nys5timzvhpcyst2muejk5m",
    ),
    (
        175 * CHUNK + 1,
        "bafybeihzfvax3rfvg2fhcfhq2dibmiy6aoyv4htm57woss2dqxmhlvorzy",
    ),
    (
        100 * MIB,
        "bafybeihl46zrfkrpwybpzskysbnhp62lrx3ib73z7fojf6ljc2kqf7iczq",
    ),
];

/// The fixture bytes: a 64-bit LCG (Knuth's MMIX constants), one byte per step.
struct Fixture {
    state: u64,
    left: u64,
}

impl Fixture {
    fn new(len: u64) -> Self {
        Self {
            state: 0x5275_7374_6472_6976,
            left: len,
        }
    }

    /// Fills `buf` with the next bytes; returns how many (0 at the end).
    fn fill(&mut self, buf: &mut [u8]) -> usize {
        let n = usize::try_from(self.left.min(buf.len() as u64)).unwrap();
        for byte in &mut buf[..n] {
            self.state = self
                .state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            *byte = (self.state >> 56) as u8;
        }
        self.left -= n as u64;
        n
    }
}

/// The builder's CID of fixture `len`, fed in pieces of `piece` bytes.
fn built(len: u64, piece: usize) -> Cid {
    let mut builder = UnixFsBuilder::new(Chunker::default());
    let mut fixture = Fixture::new(len);
    let mut buf = vec![0u8; piece];
    loop {
        let n = fixture.fill(&mut buf);
        if n == 0 {
            break;
        }
        builder.push(&buf[..n]);
    }
    assert_eq!(builder.len(), len);
    builder.finish().unwrap()
}

#[test]
fn small_fixtures_match_kubo() {
    for (len, cid) in FIXTURES.iter().filter(|(len, _)| *len <= MIB) {
        assert_eq!(built(*len, 64 * 1024).as_str(), *cid, "{len} bytes");
    }
}

#[test]
fn multi_level_fixtures_match_kubo() {
    for (len, cid) in FIXTURES.iter().filter(|(len, _)| *len > MIB) {
        assert_eq!(built(*len, 1024 * 1024).as_str(), *cid, "{len} bytes");
    }
}

/// Property test: however the input is split, the CID is the same, and it is the CID
/// `FakeIpfs::add` records for the same bytes.
#[tokio::test]
async fn any_split_gives_the_same_cid_as_the_fake_node() {
    use crate::fakes::{FakeBlobStore, FakeIpfs};
    use crate::ports::BlobStore;
    use crate::ports::ipfs::{AddOptions, IpfsPort};
    use crate::publishing::CiphertextStream;
    use futures::StreamExt;

    let mut rng = Fixture::new(u64::MAX);
    let mut draw = |bound: u64| {
        let mut b = [0u8; 8];
        rng.fill(&mut b);
        u64::from_le_bytes(b) % bound
    };
    let blobs = FakeBlobStore::default();
    let ipfs = FakeIpfs::default();
    for case in 0..24 {
        let len = match case % 3 {
            0 => draw(4 * KIB),
            1 => CHUNK - 2 + draw(5),
            _ => draw(3 * MIB),
        };
        let mut content = vec![0u8; usize::try_from(len).unwrap()];
        Fixture::new(len).fill(&mut content);
        let mut builder = UnixFsBuilder::new(Chunker::default());
        let mut rest = content.as_slice();
        while !rest.is_empty() {
            let take = usize::try_from(1 + draw(300 * KIB))
                .unwrap()
                .min(rest.len());
            builder.push(&rest[..take]);
            rest = &rest[take..];
        }
        let local = builder.finish().unwrap();
        assert_eq!(local, built(len, 4096), "{len} bytes");

        let key = format!("t/case-{case}");
        let body = futures::stream::iter([Ok(bytes::Bytes::from(content))]).boxed();
        blobs.put(&key, body, len).await.unwrap();
        let stream = CiphertextStream::open(&blobs, &key, len).await.unwrap();
        let node = ipfs.add(stream, AddOptions::default()).await.unwrap();
        assert_eq!(node, local, "{len} bytes");
    }
}

/// The builder streams: on a 1 GiB input it never holds more than one chunk and one full
/// node's links per level (three levels at this size).
#[test]
fn memory_stays_bounded_on_a_one_gib_stream() {
    let cap = usize::try_from(CHUNK).unwrap() + 3 * LINKS_PER_NODE * std::mem::size_of::<Link>();
    let mut builder = UnixFsBuilder::new(Chunker::default());
    let piece = vec![0xA5u8; 1024 * 1024];
    let mut peak = 0;
    for _ in 0..1024 {
        builder.push(&piece);
        peak = peak.max(builder.buffered());
    }
    assert!(peak <= cap, "{peak} > {cap}");
    assert_eq!(builder.len(), 1024 * MIB);
    builder.finish().unwrap();
}

#[test]
fn encodings_follow_protobuf_and_base32() {
    let mut out = Vec::new();
    put_varint(&mut out, 300);
    assert_eq!(out, [0xac, 0x02]);
    assert_eq!(
        cid_text(&cid_bytes(RAW, b"hello")).as_str(),
        "bafkreibm6jg3ux5qumhcn2b3flc3tyu6dmlb4xa7u5bf44yegnrjhc4yeq"
    );
}

/// Where the CI test writes the fixtures for the CLI: `.compat/unixfs-fixtures`.
fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.compat/unixfs-fixtures")
}

fn write_fixture(len: u64) -> PathBuf {
    let path = fixture_dir().join(format!("fixture-{len}.bin"));
    let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
    let mut fixture = Fixture::new(len);
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = fixture.fill(&mut buf);
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).unwrap();
    }
    file.flush().unwrap();
    path
}

/// Against the pinned Kubo CLI (`RUSTDRIVE_KUBO_CLI`, set by `decentral.yml`). Skipped without
/// it, unless `RUSTDRIVE_KUBO_URL` says the IPFS services are expected (C21).
#[test]
fn ipfs_kubo_unixfs_matches_the_cli() {
    let Some(cli) = std::env::var_os("RUSTDRIVE_KUBO_CLI") else {
        assert!(
            std::env::var_os("RUSTDRIVE_KUBO_URL").is_none(),
            "RUSTDRIVE_KUBO_URL is set but RUSTDRIVE_KUBO_CLI is not"
        );
        eprintln!("skipped: RUSTDRIVE_KUBO_CLI is not set");
        return;
    };
    std::fs::create_dir_all(fixture_dir()).unwrap();
    let mut wrong = Vec::new();
    for (len, recorded) in FIXTURES {
        let path = write_fixture(len);
        let out = std::process::Command::new(&cli)
            .args([
                "add",
                "--only-hash",
                "--cid-version=1",
                "--raw-leaves",
                "-Q",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let kubo = String::from_utf8(out.stdout).unwrap().trim().to_owned();
        std::fs::remove_file(&path).unwrap();
        let local = built(len, 1024 * 1024);
        if local.as_str() != kubo || kubo != recorded {
            wrong.push(format!(
                "{len}: kubo {kubo}, builder {local}, recorded {recorded}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
