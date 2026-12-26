//! #14263: scoping to one document file keeps its named chunks after M005.
//!
//! Why: the Markdown, TOML, YAML and XML chunkers write
//! `{file}::{type}::{name}::{start}`, the shape a migrated index rejects as
//! outdated, so a `path_prefix` naming one such file dropped its named chunks
//! and the batch-remove orphan sweep missed their vectors.
//! What: every id here comes from the real chunker and every index is marked
//! migrated. The near misses are ids of files whose names look like a chunk id
//! of the selected file; the sweep deletes, so it must not select one.
//! Test: the functions below.

use std::collections::BTreeSet;

use super::super::ingest::window_split::split_at_window;
use super::window_split_10481::{roots, tokenizer, WINDOW};
use super::*;
use crate::core::chunk_id::ChunkIdShapes;
use crate::core::chunker::chunk_ast;
use crate::core::path_selection::PathSelection;
use crate::core::store::path_match::matches_chunk_id;

const DIM: usize = 32;

/// One file per document chunker. Each chunk holds one unique `zq…` word.
/// The last four headings look like a tailed id or a longer path's id.
const DOCS: [(&str, &str); 4] = [
    (
        "docs/guide.md",
        "---\ntitle: zqfront guide\n---\n\n# Setup\n\nzqsetup body\n\n\
         ## ChunkType::Function labels\n\nzqlabels body\n\n\
         ### Duration::sub\n\nzqsub body\n\n\
         ### x::dup\n\nzqdup body\n\n\
         ### 4.2 testing::Test::SetUp\n\nzqtesting body\n\n\
         ## 1.3 syn::Enum::parse\n\nzqsyn body\n",
    ),
    (
        "Cargo.toml",
        "[package]\nname = \"zqpackage\"\n\n[workspace.dependencies]\nserde = \"zqdeps\"\n\n\
         [\"a::b\"]\nkey = \"zqcolons\"\n",
    ),
    (
        "deploy/stack.yaml",
        "services:\n  web: zqservices\n\nvolumes:\n  data: zqvolumes\n",
    ),
    (
        "data/books.xml",
        "<library>\n  <book>\n    <title>zqbook</title>\n  </book>\n  \
         <x:film>\n    <title>zqfilm</title>\n  </x:film>\n</library>\n",
    ),
];

/// `(id, unique word)` for each named chunk the real chunker makes of `file`.
fn named_chunks(file: &str, content: &str) -> Vec<(String, String)> {
    let named: Vec<(String, String)> = chunk_ast(file, content)
        .0
        .into_iter()
        .filter(|c| c.function_name.is_some())
        .map(|c| {
            let word = c
                .content
                .split(|ch: char| !ch.is_ascii_alphanumeric())
                .find(|w| w.starts_with("zq"))
                .unwrap_or_else(|| panic!("no unique word in {}", c.id));
            (c.id.clone(), word.to_string())
        })
        .collect();
    assert!(named.len() >= 2, "setup: {file} made {named:?}");
    named
}

/// Every chunk id the real chunker makes of `file`.
fn chunk_ids(file: &str, content: &str) -> Vec<String> {
    let ids: Vec<String> = chunk_ast(file, content)
        .0
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert!(!ids.is_empty(), "setup: {file} made no chunk");
    ids
}

/// The ids the real window split gives the chunks of `file`.
fn window_ids(file: &str, content: &str) -> Vec<String> {
    let chunks = chunk_ast(file, content).0;
    let (windows, _, _) = split_at_window(&tokenizer(), WINDOW, &roots(), chunks);
    windows.into_iter().map(|c| c.id).collect()
}

fn files(file: &str) -> PathSelection {
    PathSelection::Files(BTreeSet::from([file.to_string()]))
}

fn prefix(p: &str) -> PathSelection {
    PathSelection::Prefix(BTreeSet::from([p.to_string()]))
}

/// The search and the vector lane, scoped to one file on a migrated index.
#[tokio::test]
// #11445: this file attaches a corpus; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn a_scoped_search_returns_named_document_chunks_on_a_migrated_index() {
    on_both(a_scoped_search_returns_named_document_chunks_on_a_migrated_index_on).await;
}

async fn a_scoped_search_returns_named_document_chunks_on_a_migrated_index_on(on: TestEngine) {
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("usearch new"));
    let idx = CodeIndexer::new("doc-scope-14263", TEST_ROOT)
        .with_components(Arc::new(MockEmbedder::new(DIM)), store.clone());
    let idx = on.indexer(idx).await;
    let batch: Vec<(String, String)> = DOCS
        .iter()
        .map(|(f, c)| ((*f).to_string(), (*c).to_string()))
        .collect();
    idx.index_files_batch(&batch).await.expect("index");
    idx.set_chunk_ids_migrated();
    assert_eq!(idx.chunk_id_shapes(), ChunkIdShapes::NewOnly, "setup");

    let mut missing = Vec::new();
    for (file, content) in DOCS {
        for (id, word) in named_chunks(file, content) {
            for path_prefix in [None, Some(file.to_string()), Some(abs(file))] {
                let hits = idx
                    .search(&SearchQuery {
                        text: word.clone(),
                        top_k: 10,
                        expand_graph: false,
                        compact: false,
                        stage: Some(SearchStage::Lexical),
                        path_prefix: path_prefix.clone(),
                        ..Default::default()
                    })
                    .await
                    .expect("search");
                if !hits.iter().any(|h| h.id == id) {
                    missing.push(format!("search under {path_prefix:?}: {id}"));
                }
            }
        }

        let vector_ids: BTreeSet<String> = store
            .search_filtered(&[0.1; DIM], 50, Some(file), &[], idx.chunk_id_shapes())
            .await
            .expect("vector lane")
            .into_iter()
            .map(|h| h.chunk_id)
            .collect();
        let own: BTreeSet<String> = chunk_ids(file, content).into_iter().collect();
        assert!(vector_ids.is_subset(&own), "{file}: {vector_ids:?}");
        missing.extend(
            own.difference(&vector_ids)
                .map(|id| format!("vector lane under {file}: {id}")),
        );
    }
    assert!(missing.is_empty(), "{missing:#?}");
}

/// Every extension `chunk_document` handles today. The list is by hand: a new
/// document extension needs a row here, and nothing fails without it.
#[test]
#[serial_test::parallel]
fn every_document_extension_matches_its_own_ids_after_m005() {
    let [(_, md), (_, toml), (_, yaml), (_, xml)] = DOCS;
    for (file, content) in [
        ("a/x.md", md),
        ("a/x.mdx", md),
        ("a/README.MD", md),
        ("a/x.toml", toml),
        ("a/x.yaml", yaml),
        ("a/x.yml", yaml),
        ("a/x.xml", xml),
        ("a/x.json", "{\"k\": 1}\n"),
        ("a/x.txt", "one\n\ntwo\n"),
        ("a/x.log", "one\n\ntwo\n"),
        // A path holding `:` and `::` still matches its own ids.
        ("a/v1:2::x.md", md),
    ] {
        for id in chunk_ids(file, content) {
            let shapes = ChunkIdShapes::NewOnly;
            assert!(matches_chunk_id(&id, Some(file), &[], shapes), "{id}");
            assert!(files(file).selects_chunk_id(&id, shapes), "{id}");
        }
    }
}

/// Ids that start with `Cargo.toml` or `docs/guide.md` and belong to another
/// file, or are outdated ids of a kind that carries an end line today.
fn near_misses() -> Vec<String> {
    let [(_, md), (_, toml), (_, yaml), (_, xml)] = DOCS;
    let mut ids = Vec::new();
    for (file, content) in [
        ("Cargo.toml.md", md),
        ("Cargo.toml:old.toml", toml),
        ("Cargo.toml::old.toml", toml),
        ("Cargo.toml::Constant::old.toml", toml),
        ("Cargo.toml::Constant::dir/old.toml", toml),
        ("Cargo.toml::Constant::a::old.toml", toml),
        ("Cargo.toml::Constant::notes.md", md),
        ("Cargo.toml::Constant::stack.yml", yaml),
        ("Cargo.toml::Constant::books.xml", xml),
        ("Cargo.toml::Docstring::notes.md", md),
        ("Cargo.toml::Constant::log.txt", "one\n\ntwo\n"),
        ("Cargo.toml::Constant::9", "one\ntwo\n"),
        ("docs/guide.md::Docstring::notes.md", md),
        ("docs/guide.md::Docstring::old.toml", toml),
        ("docs/guide.md:9.md", md),
        // A name that is only an extension.
        ("Cargo.toml::Constant::.md", md),
        ("docs/guide.md::Docstring::.toml", toml),
    ] {
        ids.extend(chunk_ids(file, content));
    }
    // Unnamed chunks of a longer path, with the `::dup::` and `::sub::` tails.
    let one_line = format!("[{}]", ["1"; 60].join(", "));
    let dups = window_ids("Cargo.toml::Constant::data.json", &one_line);
    let dup = "Cargo.toml::Constant::data.json:1:1::dup::1";
    assert!(dups.iter().any(|id| id == dup), "setup: {dups:?}");
    let subs = chunk_ids("Cargo.toml::Constant::big.rs", &"// line\n".repeat(250));
    let sub = "Cargo.toml::Constant::big.rs:1:250::sub::1";
    assert!(subs.iter().any(|id| id == sub), "setup: {subs:?}");
    ids.extend(dups);
    ids.extend(subs);
    ids.extend(
        [
            // Outdated: a `.rs` id with no end line, under a lookalike path.
            "Cargo.toml::Constant::a.rs::Function::f::5",
            // Outdated or foreign kinds: these chunkers never write them.
            "Cargo.toml::Function::f::5",
            "docs/guide.md::Constant::k::5",
            "Cargo.toml::Constant::data.json:1:1::dup::1::sub::2",
            // Positional text before a tail, also under a path with no extension.
            "docs/guide.md::Docstring::data.json:1:1::dup::1",
            "docs/guide.md::Docstring::big.rs:1:250::sub::1",
            "docs/guide.md::Docstring::LICENSE:1:1::dup::1",
            // Also the id of a heading `src/auth.rs::Function::login`: ambiguous.
            "docs/guide.md::Docstring::src/auth.rs::Function::login::5",
            "docs/guide.md::Docstring::4.2 a.rs::Function::f::5",
            // Not a whole suffix.
            "Cargo.toml::Constant::k::5:9",
            "Cargo.toml::Constant::k::",
            "Cargo.toml::Constant::5",
        ]
        .map(String::from),
    );
    ids
}

/// The #3401 and #6581 rejections still hold on a migrated index.
#[test]
#[serial_test::parallel]
fn lookalike_paths_and_outdated_ids_stay_rejected_after_m005() {
    let shapes = ChunkIdShapes::NewOnly;
    let mut accepted = Vec::new();
    for id in near_misses() {
        for file in ["Cargo.toml", "docs/guide.md"] {
            if matches_chunk_id(&id, Some(file), &[], shapes)
                || files(file).selects_chunk_id(&id, shapes)
            {
                accepted.push(format!("{file} took {id}"));
            }
        }
    }
    assert!(accepted.is_empty(), "{accepted:#?}");
    // A kind that carries an end line today, in the file it would belong to.
    for (file, id) in [
        ("src/lib.rs", "src/lib.rs::Function::f::5"),
        ("src/lib.rs", "src/lib.rs::Constant::K::5"),
        ("src/lib.rs", "src/lib.rs::Class::C::5::dup::1"),
        ("src/A.java", "src/A.java::Class::A::5"),
        ("src/foo", "src/foo::Constant::k::5"),
        ("src/foo", "src/foo::bar.toml::Constant::k::5"),
    ] {
        assert!(!matches_chunk_id(id, Some(file), &[], shapes), "{id}");
        assert!(!files(file).selects_chunk_id(id, shapes), "{id}");
    }
}

/// The orphan sweep deletes a removed document's vectors and nothing else.
#[tokio::test]
#[serial_test::parallel]
async fn batch_remove_sweeps_orphaned_document_vectors_and_spares_near_misses() {
    type Select = fn(&str) -> PathSelection;
    let selections: [(&str, Select); 2] = [("files", files), ("prefix", prefix)];
    for (label, select) in selections {
        let dir = tempfile::tempdir().expect("tempdir");
        let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("usearch new"));
        let mut idx = CodeIndexer::new(format!("doc-sweep-14263-{label}"), TEST_ROOT)
            .with_components(Arc::new(MockEmbedder::new(DIM)), store.clone());
        idx.set_corpus_store(Arc::new(
            CorpusStore::open(&dir.path().join("index.redb")).expect("open corpus"),
        ));
        idx.set_chunk_ids_migrated();

        // Orphans: vectors with no corpus row.
        let mut vectors = near_misses();
        for (file, content) in DOCS {
            vectors.extend(chunk_ids(file, content));
        }
        let mut left: BTreeSet<String> = vectors.iter().cloned().collect();
        for (n, id) in left.iter().enumerate() {
            let mut v = vec![0.1; DIM];
            v[n % DIM] = 1.0 + n as f32;
            store.upsert(id, v).await.expect("upsert");
        }

        for (file, content) in DOCS {
            idx.remove_files_matching(&select(file))
                .await
                .expect("batch removal");
            for id in chunk_ids(file, content) {
                assert!(left.remove(&id), "setup: {id} listed once");
            }
            let held: BTreeSet<String> = store
                .ids_where(&|_| true)
                .await
                .expect("ids")
                .into_iter()
                .collect();
            assert_eq!(held, left, "{label}: after removing {file}");
        }
    }
}
