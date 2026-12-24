## Get started

Setup takes two steps. You do not configure anything by hand.

1. **Run the installer.** It installs the binaries and content and sets up the
   harness. It does not start a session.

   Before you run it, install Claude Code, git, curl, tmux and python3 3.9 or newer. On Ubuntu, run `sudo apt-get update && sudo apt-get install -y curl ca-certificates git python3 tmux` (as root, leave out `sudo`), and install Claude Code separately.

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
   ```

   Then open a new terminal, or run `export PATH="$HOME/.cargo/bin:$PATH"`.

   On Linux, the installer does not start the memory and search services. Start them with `trusty-memory start` and `trusty-search start`. On Linux, `trusty-search start` may print Terminated and exit with status 143; the service still starts, and `trusty-search health` confirms it.

2. **Start the Architect.** The installer prints this as its next step:

   ```
   Next step:
     tm architect
   The Architect configures the rest.
   ```

The Architect configures the rest. The installer does every setup step that
has one right answer; the Architect handles the configuration that needs a
decision.

**Manual route.** Run `cargo install trusty-search`, then `trusty-search start`.

## Three lanes, one ranking

A grep knows the token you typed. An embedding knows what you meant. A symbol
graph knows what calls what. trusty-search runs all three over the same corpus
and merges them with Reciprocal Rank Fusion, so a query lands whether you
spelled the identifier right or only described it.

- **Lexical.** A code-aware BM25 that splits `CodeIndexer` into `code` and
  `indexer`, so a half-remembered identifier still matches.
- **Vector.** An HNSW index over usearch, holding 384-dimension embeddings
  produced locally — no text leaves the machine to be indexed. Vectors are
  stored as f16 by default, half the bytes of f32 at the same measured recall;
  `trusty-search quantize` re-encodes an existing index in place for anyone who
  indexed before the switch.
- **Graph.** A petgraph symbol graph built from tree-sitter parses, walked one or
  two hops to pull in the callers and callees around a hit.

Fusion uses a fixed damping constant of 60 — there is no relevance dial to tune
wrong.

## The query picks the weighting

Asking for a definition and asking a conceptual question want opposite rankings.
A sub-millisecond regex classifier sorts every query into one of five intents
and sets the vector/lexical weights accordingly, before any search runs.

| Intent     | Vector | Lexical | Graph-first |
| ---------- | ------ | ------- | ----------- |
| Definition | 0.3    | 0.7     | —           |
| Usage      | 0.5    | 0.5     | yes         |
| Conceptual | 0.8    | 0.2     | —           |
| Bug / debt | 0.1    | 0.9     | —           |
| Unknown    | 0.6    | 0.4     | —           |

Graph expansion is gated to Usage, where caller and callee chains are what you
actually asked for. Everywhere else it would just add noise.

A query naming a literal — a quoted string, a filename, an identifier with a
clear word boundary, or an issue reference like `#1234` — skips the weighting
table above: every chunk carrying that literal floors above every chunk that
does not, so a search for `session_mcp_scope.rs` cannot lose to a chunk that
only resembles it semantically. An unquoted phrase earns no floor.

## One daemon for the whole machine

Install once, run one process, register as many named indexes as you have
projects. Nothing is per-project except the index itself, and re-running an
index is cheap: content fingerprints skip files that have not changed, so only
the diff pays for embedding.

- Working on a branch? Pass it, and chunks from the files it touched get a 1.5×
  score multiplier — every result reports whether it was boosted.
- Don't need semantics? `--lexical-only` skips embedding entirely and leaves you
  a daemonised BM25.
- Don't need call chains? `--no-kg` skips the symbol-graph rebuild on every
  reindex.
- Memory limits — chunk caps, batch sizes, cache sizes — are computed from
  detected system RAM at startup rather than guessed at compile time. Below
  16 GB the daemon warns once and runs on a reduced tier rather than refusing
  to start.
- Clients reach the daemon over its Unix socket. `query`, `doctor` and
  `monitor` dial it, and `start --socket <absolute path>` binds a socket of your
  choosing.

## Nothing is indexed until you say so

A fresh daemon accepts zero indexes. A path has to be added to the allowlist
before it can be registered, whether the request arrives over HTTP, from the
CLI, or from an MCP tool call.

On top of that sits a denylist that the allowlist cannot override: credential
directories such as `.ssh`, `.aws`, `.gnupg` and `.kube`, paths carrying secret
markers, and the top level of your home directory. Those are refused with the
matched pattern named in the error, not silently skipped.

Files over a size cap are skipped and listed in the index status. The caps
default to 1 MiB for source files and 10 MiB for PDF and Office documents.
Set `source_file_max_bytes` or `office_file_max_bytes` in `.trusty-search.yaml`
to raise either one, up to a hard ceiling of 256 MiB. The caps are set when
the index is registered; to change them, delete the index and re-index.

## 24 tools over MCP

The MCP server speaks stdio and HTTP/SSE and exposes each retrieval lane
separately, so an agent can pick the one that fits the question instead of
always paying for the fused search.

Every result-returning tool folds its response to a 48 KiB ceiling by
default — a hit is never cut mid-record, and the response reports what it
withheld and how to fetch the rest. A `compact` flag on the five search tools
trims each hit to the fields a caller who is about to open the file actually
needs, about 63% fewer bytes.

```
search · search_lexical · search_semantic · search_kg · search_all ·
search_similar · get_call_chain · grep · typeahead · index_file · remove_file ·
remove_files · list_indexes · create_index · delete_index · reindex · index_status ·
list_chunks · search_health · chat · console_metrics · add_root · embed_missing · ensure_project
```
