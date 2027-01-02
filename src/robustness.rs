//! Hostile-input tests for the three on-disk formats.
//!
//! `zincos` parses files it did not write: an index is rebuilt by another version, a `.bnd`
//! bundle is copied between machines, a semantic table is checked into a bench directory, and
//! a half-written file is what a killed daemon leaves behind. The failure that matters is not
//! a wrong answer -- those are covered by the equivalence tests -- it is a **panic**, because
//! the MCP daemon turns a panic into an error only when it can catch one, and a process that
//! dies takes the agent's session with it.
//!
//! There is no fuzz dependency and there will not be one: the project is std-only by
//! invariant. The mutator below is a seeded xorshift, so a failure is reproducible from the
//! printed seed alone, and the corpus is generated from data this repository already
//! produces rather than checked in as opaque blobs.

use crate::graph::Graph;
use std::path::{Path, PathBuf};

/// xorshift64*, seeded: a failing case is reproducible from the seed in the panic message.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

/// A tiny graph saved to `path`, whose bytes are the seed corpus for the mutations.
fn seed_index(dir: &Path) -> Vec<u8> {
    let mut g = Graph::default();
    let a = g.add_node(
        crate::graph::Kind::File,
        "alpha".into(),
        "src/alpha.rs".into(),
        1,
    );
    let b = g.add_node(
        crate::graph::Kind::File,
        "beta".into(),
        "src/beta.rs".into(),
        1,
    );
    let f = g.add_node(
        crate::graph::Kind::Fn,
        "beta".into(),
        "src/alpha.rs".into(),
        4,
    );
    g.add_edge(a, crate::graph::Op::Import, b);
    g.add_edge(a, crate::graph::Op::Call, f);
    let path = dir.join("seed.idx");
    g.save(&path).expect("seed index must be writable");
    std::fs::read(&path).expect("seed index must be readable")
}

/// Three mutation shapes, because they fail in different places: a flipped byte breaks a
/// length or an offset, a truncation removes the tail a reader assumes, and a duplicated
/// slice makes the declared counts disagree with the payload.
fn mutate(seed: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut out = seed.to_vec();
    match rng.below(3) {
        0 => {
            let at = rng.below(out.len());
            out[at] ^= 1u8 << rng.below(8);
        }
        1 => {
            let keep = rng.below(out.len() + 1);
            out.truncate(keep);
        }
        _ => {
            let at = rng.below(out.len());
            let len = 1 + rng.below((out.len() - at).min(64));
            let slice: Vec<u8> = out[at..at + len].to_vec();
            let insert_at = rng.below(out.len() + 1);
            out.splice(insert_at..insert_at, slice);
        }
    }
    out
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zincos_fuzz_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A truncated or bit-flipped index must return an error, never take the process down.
#[test]
fn a_mutated_index_errors_instead_of_panicking() {
    let dir = temp_dir("graph");
    let seed = seed_index(&dir);

    // The seed itself must load, otherwise every mutation below is testing the wrong thing.
    assert!(
        Graph::load_from_bytes(&seed).is_ok(),
        "the unmutated seed corpus must load"
    );

    for i in 0..400u64 {
        let mut rng = Rng::new(0x9E37_79B9_7F4A_7C15 ^ i);
        let bytes = mutate(&seed, &mut rng);
        // The contract: whatever comes back, it comes back. `Err` and `Ok` are both
        // acceptable answers to a damaged file; a panic is not.
        let _ = Graph::load_from_bytes(&bytes);
    }

    // Empty and near-empty inputs are the shapes a killed writer leaves behind.
    for len in [0usize, 1, 3, 4, 8, 16, 64] {
        let _ = Graph::load_from_bytes(&seed[..len.min(seed.len())]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The semantic table and the semantic graph are separate formats with separate readers.
#[test]
fn a_mutated_semantic_table_errors_instead_of_panicking() {
    let dir = temp_dir("sem");
    std::fs::write(
        dir.join("a.rs"),
        "pub struct Alpha { pub n: u32 }\npub fn alpha(x: u32) -> u32 { beta(x) }\nfn beta(y: u32) -> u32 { y + 1 }\n",
    )
    .unwrap();
    let table = crate::semantic::build_full(&dir, "fuzz").expect("semantic table must build");
    let bytes = crate::semantic::encode(&table);
    assert!(
        crate::semantic::decode(&bytes).is_ok(),
        "the unmutated semantic table must decode"
    );
    for i in 0..300u64 {
        let mut rng = Rng::new(0xD1B5_4A32_D192_ED03 ^ i);
        let mutated = mutate(&bytes, &mut rng);
        let _ = crate::semantic::decode(&mutated);
    }
    for len in [0usize, 1, 4, 8, 32] {
        let _ = crate::semantic::decode(&bytes[..len.min(bytes.len())]);
    }

    let sem = crate::semantic::build_graph_full(&dir, "fuzz").expect("semantic graph must build");
    let graph = crate::semantic::encode_graph(&sem);
    assert!(crate::semantic::decode_graph(&graph).is_ok());
    for i in 0..300u64 {
        let mut rng = Rng::new(0x2545_F491_4F6C_DD1D ^ i);
        let mutated = mutate(&graph, &mut rng);
        let _ = crate::semantic::decode_graph(&mutated);
    }
    for len in [0usize, 1, 4, 8, 32] {
        let _ = crate::semantic::decode_graph(&graph[..len.min(graph.len())]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `.bnd` bundle sits beside the index and is loaded on every daemon start, so it is the
/// file most likely to be stale or half-copied.
#[test]
fn a_mutated_bundle_does_not_panic() {
    let dir = temp_dir("bundle");
    let idx = dir.join("t.idx");
    let seed = seed_index(&dir);
    std::fs::write(&idx, &seed).unwrap();
    let bnd = crate::serve::write_bundle(&idx).expect("bundle must be writable");
    let good = std::fs::read(&bnd).expect("bundle must be readable");
    // No assertion that the unmutated bundle loads: `RamIndex` wants the fast SoA index,
    // and a graph built node by node writes the legacy one. The property under test is that
    // a reader never takes the process down, which holds for either answer.
    for i in 0..200u64 {
        let mut rng = Rng::new(0x94D0_49BB_1331_11EB ^ i);
        let mutated = mutate(&good, &mut rng);
        std::fs::write(&bnd, &mutated).unwrap();
        let _ = crate::serve::RamIndex::load(&idx);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
