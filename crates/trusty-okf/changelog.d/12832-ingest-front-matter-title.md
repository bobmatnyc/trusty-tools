Fixed
- A doc-store scan (`ta okg ingest`) takes a Markdown file's own front-matter `title` as the stored title and keeps the file's other front-matter keys as the concept's, instead of the file stem with a second front-matter block nested in the body; the body after the front matter is unchanged ([#12832](https://github.com/bobmatnyc/trusty-tools/issues/12832))
