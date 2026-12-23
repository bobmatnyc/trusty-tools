Fixed
- An ask reply that saved some files but claims an artifact it did not save, such as "I saved the article and the teaser." with only the article written, now gets a note: "Not saved: the teaser. No such file was written this turn." Before, only a claim naming a file name was checked, so this claim passed unchanged. A claim of only the saved artifacts stays as written (#12832).
