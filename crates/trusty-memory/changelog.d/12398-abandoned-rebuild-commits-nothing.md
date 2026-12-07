Fixed
- An embedder-identity rebuild or forced re-embed that ran out of its operation budget while it waited on a busy vector store no longer writes anything when the store frees later. Before, the caller got the error and was told the old vectors were unchanged, but the abandoned re-embed could still replace every vector and the stamp afterwards (#12398).
