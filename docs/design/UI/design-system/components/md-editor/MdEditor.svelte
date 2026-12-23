<!--
  Svelte 5 wrapper for the shared Markdown editor (#13102).

  Why: Svelte consumers mount the editor as a component with a bindable value
  instead of driving createMdEditor by hand.
  What: mounts through mountMdEditor, so a failed load or a throw degrades to
  the textarea. `value` is two-way; a parent change calls setValue. `readonly`,
  `placeholder` and `ariaLabel` are read at mount: wrap the component in a
  {#key} block to change them. `load` defaults to importing the source; a
  consumer with a prebuilt bundle passes its own loader.
  Test: the framework-neutral parts it calls are covered by fallback.test.js
  and mdEditor.test.js.
-->
<script>
  import { untrack } from 'svelte';
  import { mountMdEditor } from './src/fallback.js';

  let {
    value = $bindable(''),
    onsave = undefined,
    oncancel = undefined,
    readonly = false,
    placeholder = '',
    ariaLabel = 'Markdown',
    load = () => import('./src/mdEditor.js'),
    class: cls = '',
  } = $props();

  let host;
  let editor = $state.raw(null);

  $effect(() => {
    const init = untrack(() => ({ value, readonly, placeholder, ariaLabel }));
    let gone = false;
    let mounted = null;
    mountMdEditor(host, {
      ...init,
      onchange: (v) => { value = v; },
      onsave: (v) => onsave?.(v),
      oncancel: () => oncancel?.(),
    }, load).then((ed) => {
      if (gone) ed.destroy();
      else { mounted = ed; editor = ed; }
    });
    return () => { gone = true; mounted?.destroy(); editor = null; };
  });

  $effect(() => {
    const next = value;
    if (editor && editor.getValue() !== next) editor.setValue(next);
  });

  export function focus() { editor?.focus(); }
</script>

<div bind:this={host} class="md-editor {cls}"></div>
