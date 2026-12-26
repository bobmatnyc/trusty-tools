Fixed

- A title that holds a sentence mark, such as `Dr. Smith Notes`, `Vol. 2 Notes` or `Why? Notes`, is recognised in an open, build or revise request. When several documents have it, `ta ask` now asks which one is meant instead of running the request. When documents share a title, the exact path of one counts more than the file name of another: `noon.md` picks the document in the top folder, not `a/noon.md` ([#14319](https://github.com/bobmatnyc/trusty-tools/issues/14319))
