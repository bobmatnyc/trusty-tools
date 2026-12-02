Breaking

- `download::Outcome::Fallback` gains a `failure: Option<PrebuiltFailure>`
  field. A `match` or construction that names the variant's fields must add
  it or use `..`. `PrebuiltFailure` is a new `#[non_exhaustive]` enum:
  `ReleaseList(ReleaseListUnavailable)` when the GitHub release list could not
  be fetched, `Archive(ArchiveUnavailable)` when a resolved release's archive
  was not. Both structs are new public types in `download` (Refs #12262,
  #12278).
