import { defineConfig } from 'vite';

// Why: pages with no build step (the TA docs page) load the editor as one
// prebuilt ES module served at `/design/md-editor.js` (#13102).
// What: a library build of `src/index.js` into the committed
// `bundle/md-editor.js`, one file, minified. `pnpm build` then runs
// `scripts/check-bundle.mjs --stamp`, which fails over the gzip budget and
// records the source digest the freshness check compares.
// Tests run in jsdom with at most 4 workers.
// Test: `pnpm build` then `pnpm check:bundle`; `pnpm test`.
export default defineConfig({
  build: {
    lib: { entry: 'src/index.js', formats: ['es'], fileName: () => 'md-editor.js' },
    outDir: 'bundle',
    emptyOutDir: false,
    minify: 'esbuild',
    target: 'es2022',
    sourcemap: false,
    // #13102: @lezer/highlight builds `classHighlighter` with a top-level
    // `tagHighlighter([...])` call whose table calls the `tags` modifiers;
    // none is marked pure, so the table survived tree-shaking though nothing
    // imports it. It held the text `<ident>.local(`, which the public-leak
    // HOSTNAME pattern matches. Naming `tags` here marks every `tags.<m>(...)`
    // call pure as well, so Rollup drops the unused table; a used result is
    // still kept.
    // Test: `source.test.js` "the bundle holds no HOSTNAME-shaped text".
    rollupOptions: { treeshake: { manualPureFunctions: ['tagHighlighter', 'tags'] } },
  },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.js'],
    setupFiles: ['test/setup.js'],
    maxWorkers: 4,
  },
});
