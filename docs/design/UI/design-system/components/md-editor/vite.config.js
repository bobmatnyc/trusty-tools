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
  },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.js'],
    setupFiles: ['test/setup.js'],
    maxWorkers: 4,
  },
});
