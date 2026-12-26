Fixed

- A title that holds a sentence mark, such as `Dr. Smith Notes`, `Vol. 2 Notes` or `Why? Notes`, is recognised in an open, build or revise request and after `by title:`. When several documents have it, `ta ask` now asks which one is meant, and a title that is not found is named whole, not as `Dr`. When documents share a title, the exact path of one counts more than the file name of another: `noon.md` picks the document in the top folder, not `a/noon.md`, unless the request also names that other document's folder or path ([#14319](https://github.com/bobmatnyc/trusty-tools/issues/14319))
