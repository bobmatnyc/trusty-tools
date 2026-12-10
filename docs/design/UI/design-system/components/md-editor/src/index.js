// Entry of the built bundle `bundle/md-editor.js` (#13102). Pages without a
// build step load it with `import("/design/md-editor.js?v=<hash>")`.
export { createMdEditor } from './mdEditor.js';
export { createLazyViews } from './lazyViews.js';
export { createTextareaEditor, mountMdEditor } from './fallback.js';
export { lineSeparatorOf } from './eol.js';
