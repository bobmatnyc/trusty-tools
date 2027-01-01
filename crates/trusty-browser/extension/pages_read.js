// Page reads for activation-code grants (#11239, docs/activation-codes.md), split from pages.js.
// pages.js loads this file first (importScripts in the worker; a script tag in tests). Top-level code touches
// no `chrome` API. pageInspect is injected by chrome.scripting.executeScript, so it is self-contained.
globalThis.TrustyPageRead = (() => {
  // Why: an agent addresses elements by refs, never by selectors, and must be able to reuse a ref across
  //   reads of an unchanged page (#11355).
  // What: walks the top document, its open shadow roots and same-origin frames (#11290), and returns the read result bounded to 262144 - `reserve` UTF-8
  //   bytes. Refs live in an isolated-world registry per document: an element keeps its ref while its
  //   role-and-name signature holds, and the registry installs `resolve(ref)`, which answers the element only
  //   when it is connected and its signature still matches, else null. A ref is "<epoch>.<n>"; the random
  //   epoch keeps a ref from an earlier registry (an extension reload) from naming a new element.
  //   `options` (#11356): `scope_ref` reads one element's subtree (StaleElement when it changed),
  //   `viewport_only` keeps elements overlapping the viewport, `include_text` adds the scope's innerText, and
  //   `max_chars` bounds the encoded result. With `include_text` the text keeps up to half the bound (#11284);
  //   elements fill the rest in order of distance from the viewport; any cut sets `truncated`. An entry outside the top light DOM carries
  //   `within`, its hop path ("iframe/shadow"); viewport distance is measured in top-document coordinates.
  //   #11359: an entry listed only for onclick, tabindex >= 0 or its own cursor:pointer carries
  //   `hint:"clickable"`; `hidden` names why an entry shows nothing; `covered:true` when its centre hits another.
  //   #12777: with `attributes`, an entry also carries `class` and `id` (see named below).
  //   #14810: `include_text` covers every root the walk enters, and `text_omitted` counts what it left out (see
  //   pageText below).
  // Test: tests/extension/test_read_clickables.py `test_read_lists_non_semantic_clickables_with_a_hint`,
  //   `test_read_reports_hidden_state`, `test_read_reports_covered_from_the_centre_hit_test` (#11359);
  //   tests/test_pages_dom.py `test_read_reports_elements_and_bounds_size`,
  //   `test_refs_survive_reads_and_go_stale_when_the_element_changes`,
  //   `test_read_scopes_bounds_and_truncates_in_viewport_order`,
  //   `test_read_and_act_inside_iframes_and_shadow_roots`, `test_scope_ref_and_find_cross_shadow_roots`,
  //   `test_iframe_reads_measure_distance_in_top_coordinates`,
  //   `test_drag_reaches_a_draggable_inside_an_open_shadow_root` (#11288); tests/extension/test_frames.mjs
  //   `include_text keeps a text share on an element-heavy page` (#11284). Mode "find" is page_find (see find below).
  // #14813: `options.pin` is the attached address this read is fixed to.
  function pageInspect(mode, reserve, options) {
    if (options.pin !== undefined && location.href !== options.pin) return {error:"DocumentChanged"};
    const LIMIT = 262144 - reserve, KEY = "__trustyBrowserRefs";
    const epoch = () => 1 + crypto.getRandomValues(new Uint32Array(1))[0] % 999999999;
    let state = globalThis[KEY];
    if (!state || state.version !== 2) {
      state = globalThis[KEY] = {version:2, epoch:epoch(), next:0, refs:new Map(), byEl:new WeakMap()};
    }
    let truncated = false;
    const cut = (value, max) => {
      const text = String(value ?? "");
      if (text.length <= max) return text;
      truncated = true;
      return text.slice(0, max);
    };
    const clean = value => String(value ?? "").replace(/\s+/g, " ").trim();
    // #12246: the secret-field classifier; keep it identical to pages.js pageKeys's copy.
    const SECRET = ["current-password","new-password","one-time-code",
      "cc-number","cc-csc","cc-exp","cc-exp-month","cc-exp-year"];
    const secret = node => {
      if (!node || node.nodeType !== 1) return false;
      if (node.localName === "input" && node.type === "password") return true;
      for (let n = node; n && n.nodeType === 1; n = n.parentElement) {
        if ((n.getAttribute("autocomplete") || "").toLowerCase().split(/[\t\n\f\r ]+/).some(t => SECRET.includes(t))) return true;
        if (!n.isContentEditable || n.parentElement?.isContentEditable !== true) break;
      }
      return false;
    };
    // #12246 review: an <input> value is never in innerText, so it is never a replacement part.
    const field = el => el.localName !== "input" && secret(el);
    // #14812: a <form> answers `form.childNodes` with its field of that name, so a page can replace any property of it.
    // Its prototype still has the real one. A frame's elements have prototypes of their own, so no instanceof here.
    // Test: tests/js/form_field_names.test.mjs.
    const dom = (node, name) => {
      const proto = Object.getPrototypeOf(node), value = name in proto ? Reflect.get(proto, name, node) : node[name];
      return typeof value === "function" ? value.bind(node) : value;
    };
    // #12246: an element's innerText with the content of every secret field inside it removed, so no read, name
    //   or text match carries a secret contenteditable's or textarea's content. The secret list is built once.
    let secretList = null;
    const redacted = node => {
      const text = node?.innerText ?? "";
      if (!text) return "";
      // #14496: a secret select, or an element inside one, gives no text.
      const box = node.closest?.("select");
      if (box && secret(box)) return "";
      secretList ??= [...walk(document)].filter(field);
      return stripped(text, partsOf(secretList.filter(el => node.contains(el))));
    };
    // #14812: what the text of a read withholds: the secrets of every root and same-origin frame, hidden frames
    // included, since any root can repeat one. Built once, as a page can have thousands of roots.
    // A copy is often drawn with other white space than its field holds. So where a secret has white space, any run of
    // it matches, and a copy without any of it matches too. Elsewhere none may stand: "12" never matches "1 2".
    // Test: tests/extension/test_read_text_roots.py `test_a_secret_repeated_in_its_root_is_withheld`,
    //   `test_a_secret_repeated_in_another_root_is_withheld`, `test_a_short_secret_does_not_break_up_a_longer_one`,
    //   `test_a_secret_repeated_with_other_white_space_is_withheld`,
    //   `test_white_space_counts_only_where_the_secret_has_it`, `test_a_long_repetitive_secret_does_not_slow_a_read`.
    let needles = null;
    function withheld(text) {
      if (!needles) {
        const fields = [...walk(document, null, true)].filter(field);
        needles = new Set([...partsOf(fields), ...fields.map(pieces)].map(part => part.trim().replace(/\s+/g, " "))
          .flatMap(part => [part, part.replaceAll(" ", "")]).filter(Boolean));
      }
      if (!needles.size) return text;
      // `flat` is `text` with each run of white space as one space; `at` holds where each of its characters stands.
      const at = [], gone = [];
      let flat = "";
      for (let i = 0; i < text.length; i++) {
        const char = /\s/.test(text[i]) ? " " : text[i];
        if (char === " " && at.length && /\s/.test(text[i - 1])) continue;
        flat += char;
        at.push(i);
      }
      for (const part of needles) {
        for (const start of places(flat, part)) gone.push([at[start], at[start + part.length - 1] + 1]);
      }
      return without(text, gone);
    }
    // The text nodes of `el`, a space between each two: textContent joins what a <br> or a block keeps apart, and
    // innerText is no better in a frame that is not shown.
    function pieces(el) {
      const out = [], next = [el];
      for (let node; (node = next.pop());) {
        if (node.nodeType === 3) out.push(node.data);
        for (let child = dom(node, "lastChild"); child; child = dom(child, "previousSibling")) next.push(child);
      }
      return out.join(" ");
    }
    // Every place of `part` in `text`, overlapping ones too (Knuth-Morris-Pratt): a repetitive secret stays linear.
    function* places(text, part) {
      if (!text.includes(part[0])) return;
      const back = [0];
      for (let i = 1, k = 0; i < part.length && i < text.length; i++) {
        while (k && part[i] !== part[k]) k = back[k - 1];
        back.push(part[i] === part[k] ? ++k : k);
      }
      for (let i = 0, k = 0; i < text.length; i++) {
        while (k && text[i] !== part[k]) k = back[k - 1];
        if (text[i] === part[k]) k++;
        if (k < part.length) continue;
        yield i + 1 - k;
        k = back[k - 1];
      }
    }
    // The strings the secret `fields` hold.
    function partsOf(fields) {
      const parts = new Set();
      for (const el of fields) {
        // #14496: a select's value is one short option and may equal unrelated text, so it is no part either.
        for (const part of [el.innerText, el.textContent, el.localName === "select" ? null : el.value,
          dom(el, "querySelector")?.(undrawn) ? drawnText(el, true) : null]) {
          if (typeof part === "string" && part.trim()) parts.add(part).add(part.trim());
        }
      }
      return parts;
    }
    // Why: a name carries no secret of a field inside it, and a short one must not break up a longer one (#14812).
    // What: `text` without each place that holds one of `parts`. All places are found in the whole text first,
    //   overlapping ones too, and then removed together.
    // Test: tests/extension/test_secret_fields.py.
    function stripped(text, parts) {
      const gone = [];
      for (const part of parts) {
        for (let at = text.indexOf(part); at >= 0; at = text.indexOf(part, at + 1)) gone.push([at, at + part.length]);
      }
      return without(text, gone);
    }
    // `text` without the [start, end) ranges in `gone`, which may overlap.
    function without(text, gone) {
      let out = "", from = 0;
      for (const [start, end] of gone.sort((x, y) => x[0] - y[0])) {
        if (start > from) out += text.slice(from, start);
        from = Math.max(from, end);
      }
      return out + text.slice(from);
    }
    const selector = "a[href],button,input:not([type=hidden]),select,textarea,summary," +
      "[contenteditable]:not([contenteditable=false])," +
      ["button","link","checkbox","radio","tab","menuitem","option","switch","textbox","combobox","searchbox"]
        .map(role => "[role=" + role + "]").join(",") +
      ",[draggable=true],[aria-dropeffect]:not([aria-dropeffect=none]),[dropzone]";
    // #11288: a drop zone is often a bare div. When the page offers something to drag, elements whose
    // id or class names a drop target are reported too, so page_drag has a target ref.
    const DROP_NAMED = "[id*=drop i],[class*=drop i],[data-drop],[data-dropzone]";
    function implicitRole(el) {
      const tag = el.localName, type = (el.getAttribute("type") || "text").toLowerCase();
      if (tag === "a") return "link";
      if (tag === "button" || tag === "summary") return "button";
      if (tag === "select") return el.multiple || el.size > 1 ? "listbox" : "combobox";
      if (tag === "textarea" || el.isContentEditable) return "textbox";
      if (tag === "input") {
        if (type === "checkbox" || type === "radio") return type;
        if (type === "search") return "searchbox";
        if (["button","submit","reset","image"].includes(type)) return "button";
        return "textbox";
      }
      return "generic";
    }
    const roleOf = el => el.getAttribute("role") || implicitRole(el);
    // `own` false skips the element's own text: a field's content is what an agent edits, not its identity.
    function accessibleName(el, own = true) {
      const labelled = (el.getAttribute("aria-labelledby") || "").split(/\s+/).filter(Boolean)
        .map(id => redacted(el.getRootNode().getElementById?.(id))).join(" ");
      const labels = [...(el.labels || [])].map(redacted).join(" ");
      // #12246: a secret field's own content is never its name.
      for (const value of [el.getAttribute("aria-label"), labelled, labels, el.getAttribute("placeholder"),
        own ? redacted(el) : "", el.getAttribute("title"), el.getAttribute("alt")]) {
        const name = clean(value);
        if (name) return name.slice(0, 200);
      }
      return "";
    }
    const editable = el => ["input","textarea","select"].includes(el.localName) || el.isContentEditable;
    const signature = el => roleOf(el) + "\n" + accessibleName(el, !editable(el));
    // #14927: the host of `root` when it is a shadow root. A document can answer an element named "host" for `.host`.
    const hostOf = root => root.nodeType === 11 ? root.host : null;
    // #11290: the hop path from the top document's light DOM to `el` ("", "shadow", "iframe/shadow"), or null
    // when `el` is not connected to the top document through every shadow host and frame element above it.
    function hops(el) {
      const path = [];
      for (let node = el; node.isConnected;) {
        const root = node.getRootNode();
        if (root === document) return path.join("/");
        const frame = root.host ? null : root.defaultView?.frameElement;
        if (!root.host && !frame) return null;
        path.unshift(root.host ? "shadow" : "iframe");
        node = root.host || frame;
      }
      return null;
    }
    function resolve(ref) {
      const entry = state.refs.get(ref), el = entry?.el.deref();
      if (el && hops(el) !== null && signature(el) === entry.sig) return el;
      if (entry) state.refs.delete(ref);
      return null;
    }
    function refOf(el) {
      const sig = signature(el), known = state.byEl.get(el);
      if (known && state.refs.get(known)?.sig === sig) return known;
      if (known) state.refs.delete(known);
      if (state.next > 999999) Object.assign(state, {epoch:epoch(), next:0, refs:new Map(), byEl:new WeakMap()});
      const ref = state.epoch + "." + state.next++;
      state.refs.set(ref, {el:new WeakRef(el), sig});
      state.byEl.set(el, ref);
      return ref;
    }
    state.resolve = resolve;
    state.secret = secret; // #14496: pages.js pageSelect asks this copy.
    for (const [ref, entry] of [...state.refs]) {
      const el = entry.el.deref();
      if (!el || hops(el) === null) state.refs.delete(ref);
    }
    // #11359 (F7): a `clip` rect (on a positioned element) or an `inset(50%)` clip-path that leaves no area.
    function collapsed(css) {
      const clip = /^rect\((.*)\)$/.exec(css.clip)?.[1].split(/[\s,]+/).map(parseFloat);
      if (["absolute","fixed"].includes(css.position) && clip?.length === 4 && !clip.some(Number.isNaN) &&
          (clip[1] <= clip[3] || clip[2] <= clip[0])) return true;
      return /^inset\(50%/.test(css.clipPath);
    }
    // True when `node`'s overflow:hidden or overflow:clip cuts all of `box` on either axis.
    function outside(box, node, css) {
      const cuts = value => value === "hidden" || value === "clip", at = node.getBoundingClientRect();
      return cuts(css.overflowX) && (box.right <= at.left || box.left >= at.right) ||
        cuts(css.overflowY) && (box.bottom <= at.top || box.top >= at.bottom);
    }
    // #11359 (F7): why `el` shows nothing, or null. "aria-hidden" or "inert" for the attribute on it or an
    // ancestor, "opacity" for a zero opacity, "clipped" for a collapsed clip or an overflow ancestor its box
    // lies outside. Ancestors cross shadow hosts and frame elements. Overflow counts only inside el's document
    // below <body>, and only on ancestors that clip it: an absolute box escapes static ones, a fixed box all.
    function hiddenBy(el) {
      const box = el.getBoundingClientRect(), doc = el.ownerDocument;
      let escape = "";
      for (let node = el; node;) {
        const css = node.ownerDocument.defaultView.getComputedStyle(node);
        if (node.getAttribute("aria-hidden") === "true") return "aria-hidden";
        if (node.hasAttribute("inert")) return "inert";
        if (css.opacity === "0") return "opacity";
        if (collapsed(css)) return "clipped";
        if (node !== el && node.ownerDocument === doc && node !== doc.body && node !== doc.documentElement &&
            escape !== "fixed" && !(escape === "absolute" && css.position === "static")) {
          if (outside(box, node, css)) return "clipped";
          escape = "";
        }
        if (css.position === "absolute" || css.position === "fixed") escape = css.position;
        node = node.parentElement ?? node.getRootNode().host ?? node.ownerDocument.defaultView.frameElement;
      }
      return null;
    }
    // #11359 (F7): true when another element answers the hit test at el's centre, in its own root and each root
    // above it (shadow root, then host; frame document, then frame element), as pages.js pageTarget does. A
    // centre outside a viewport has no hit test, so it answers false.
    function covered(el) {
      const box = el.getBoundingClientRect();
      let x = box.left + box.width / 2, y = box.top + box.height / 2;
      for (let node = el; ;) {
        const root = node.getRootNode(), view = node.ownerDocument.defaultView;
        if (x < 0 || y < 0 || x >= view.innerWidth || y >= view.innerHeight) return false;
        const own = globalThis.trustyOverlay; // #12983: our own marks cover nothing (indicator_content.js).
        const hit = typeof own?.at === "function" ? own.at(root, x, y) : root.elementFromPoint?.(x, y);
        if (!hit) return false;
        if (hit !== node && !node.contains(hit)) return true;
        if (root.host) { node = root.host; continue; }
        const frame = view.frameElement;
        if (!frame || root === document) return false;
        const at = frame.getBoundingClientRect(), css = frame.ownerDocument.defaultView.getComputedStyle(frame);
        x += at.left + frame.clientLeft + parseFloat(css.paddingLeft);
        y += at.top + frame.clientTop + parseFloat(css.paddingTop);
        node = frame;
      }
    }
    // Why: an agent that found an element with no name must be able to tell which one it is (#12777).
    // What: `class` (page order, whole tokens, at most 512 characters) and `id`, read by literal name; no other
    //   attribute and no markup is read. A protected field, or an element in a protected select, answers nothing.
    //   A token or id over 80 characters or shaped like a secret is dropped whole and sets `attributes_cut`.
    // Test: tests/extension/test_read_attributes.py `test_attributes_add_only_class_and_id`,
    //   `test_long_and_token_shaped_names_are_dropped_and_marked`; tests/extension/test_secret_fields.py
    //   `test_a_secret_field_carries_no_attributes`.
    const opaque = name => /[0-9a-f]{32}/i.test(name) || /eyJ[\w-]{10}/.test(name) ||
      (name.match(/[A-Za-z0-9]{20,}/g) ?? []).some(run => /[A-Z]/.test(run) && /[a-z]/.test(run) && /[0-9]/.test(run));
    function named(el) {
      if (secret(el.closest("select") ?? el)) return {};
      const usable = name => name.length <= 80 && !opaque(name), out = {};
      const all = (el.getAttribute("class") || "").split(/[\t\n\f\r ]+/).filter(Boolean), id = el.getAttribute("id");
      let used = -1;
      const kept = all.filter(name => usable(name) && (used += name.length + 1) <= 512);
      if (kept.length) out.class = kept.join(" ");
      if (id && usable(id)) out.id = id;
      if (kept.length < all.length || id && !out.id) out.attributes_cut = true;
      return out;
    }
    function describe(el) {
      const tag = el.localName;
      const entry = {ref:refOf(el), tag, role:roleOf(el), name:accessibleName(el)}, path = hops(el);
      if (path) entry.within = path;
      if (tag === "input") entry.type = (el.getAttribute("type") || "text").toLowerCase();
      // #12246: a secret field (pageKeys's rule) never reports its value, in any frame.
      if (["input","textarea","select"].includes(tag) && !secret(el) &&
          !["checkbox","radio","file"].includes(entry.type)) entry.value = cut(el.value, 512);
      // #11289: a file input reports the names it holds, never Chrome's C:\fakepath value.
      if (entry.type === "file") {
        entry.files = [...(el.files || [])].slice(0, 20).map(file => cut(file.name, 255));
        if (el.multiple) entry.multiple = true;
        if (el.accept) entry.accept = cut(el.accept, 256);
      }
      if (tag === "a" && el.href) entry.href = cut(el.href, 2048);
      if (entry.type === "checkbox" || entry.type === "radio") entry.checked = el.checked;
      // #11285: a select lists its choices so page_select can name one; #14496: a secret one marks none selected.
      if (tag === "select") {
        entry.options = [...el.options].slice(0, 100).map(o => ({value:cut(o.value, 512), label:cut(clean(o.label), 200),
          ...(o.selected && !secret(el) ? {selected:true} : {}), ...(o.disabled ? {disabled:true} : {})}));
        if (el.options.length > 100) truncated = true;
      }
      if (el.disabled === true || el.getAttribute("aria-disabled") === "true") entry.disabled = true;
      if (el.getAttribute("draggable") === "true") entry.draggable = true;
      // #11359: a clickable listed for its handler, tabindex or cursor alone, and why it may not take a click.
      if (!semantic(el)) entry.hint = "clickable";
      const hidden = hiddenBy(el);
      if (hidden) entry.hidden = hidden;
      if (covered(el)) entry.covered = true;
      if (options.attributes) Object.assign(entry, named(el));
      return entry;
    }
    const bytes = value => new TextEncoder().encode(JSON.stringify(value)).length;
    // #11357: the container kinds a match reports, nearest ancestor first.
    const CONTAINERS = [["list","ul,ol,[role=list]"], ["row","tr,[role=row]"],
      ["dialog","dialog,[role=dialog],[role=alertdialog]"], ["form","form,[role=form]"],
      ["navigation","nav,[role=navigation]"], ["main","main,[role=main]"]];
    const ANY_CONTAINER = CONTAINERS.map(([, css]) => css).join(",");
    // A container's name: its label, else a row's own text, else its first heading, legend or caption.
    function containerName(box, kind) {
      const labelled = (box.getAttribute("aria-labelledby") || "").split(/\s+/).filter(Boolean)
        .map(id => redacted(box.getRootNode().getElementById?.(id))).join(" ");
      const heading = kind === "row" ? box : box.querySelector("h1,h2,h3,h4,h5,h6,legend,caption,[role=heading]");
      for (const value of [box.getAttribute("aria-label"), labelled, redacted(heading)]) {
        const name = clean(value);
        if (name) return name.slice(0, 200);
      }
      return "";
    }
    function container(el) {
      const box = el.parentElement?.closest(ANY_CONTAINER);
      if (!box) return null;
      const [kind] = CONTAINERS.find(([, css]) => box.matches(css));
      return {role:kind, name:containerName(box, kind), ref:refOf(box)};
    }
    // Why: an agent needs one element (the Delete button in the row for X), not the whole page (#11357).
    // What: matches the reported elements under `within_ref` (descendants only; StaleElement when it does not
    //   resolve) by exact `role`, and case-insensitive substrings of `name` and of `text` (the element's own
    //   text or its container's). Returns at most `limit` matches in document order, each with `in`, its nearest
    //   container, and `truncated` when more matched. #12776: with `role` or `name`, a shown container is a
    //   candidate too and, reported or not, is matched as one: its role is its own role attribute, else its
    //   kind, and `role` matches either; its name is its label, else its first heading, legend or caption.
    function find() {
      const fold = value => clean(value).toLowerCase();
      const scope = options.within_ref == null ? null : resolve(options.within_ref);
      if (options.within_ref != null && !scope) return {error:"StaleElement"};
      const result = {origin:location.origin, matches:[], truncated:false};
      // #12776: an open dialog (or list, row, form, ...) was only ever an `in`, so role=dialog found nothing.
      const boxes = options.role != null || options.name != null;
      // #12776 review: a focusable or clickable container (`<dialog tabindex=0>`, `<tr onclick>`) is one too.
      const kindOf = el => boxes ? CONTAINERS.find(([, css]) => el.matches(css))?.[0] : null;
      const candidates = boxes ? [...walk(scope ?? document)].filter(el => (reports(el) || kindOf(el)) && shown(el))
        : within(scope ?? document);
      for (const el of candidates) {
        if (el === scope) continue;
        const kind = kindOf(el), role = kind ? el.getAttribute("role") || kind : roleOf(el);
        // A row's own text is what `text` matches, never its name here, or name=Delete would return every row.
        const name = kind ? containerName(el, kind === "row" ? "" : kind) : null;
        if (options.role != null && role !== options.role && kind !== options.role) continue;
        if (options.name != null && !fold(name ?? accessibleName(el)).includes(fold(options.name))) continue;
        const box = el.parentElement?.closest(ANY_CONTAINER);
        if (options.text != null && ![el, box].some(n => n && fold(redacted(n)).includes(fold(options.text)))) continue;
        if (result.matches.length === options.limit) { result.truncated = true; break; }
        const entry = {...describe(el), in:container(el)};
        // A reported container keeps describe's hint; an unreported one was never a clickable.
        if (kind) { if (!reports(el)) delete entry.hint; Object.assign(entry, {role, name}); }
        result.matches.push(entry);
      }
      while (bytes(result) > LIMIT) { result.truncated = true; result.matches.pop(); }
      return result;
    }
    const shown = el => el.getClientRects().length > 0 &&
      el.ownerDocument.defaultView.getComputedStyle(el).visibility === "visible";
    // #11290: `root` (itself included) and everything under it in document order, descending into each open
    // shadow root after its host and each shown same-origin frame. A closed shadow root is invisible to page
    // script and a cross-origin frame's contentDocument is null, so both are skipped.
    // #14810: `seen`, when given, hears of each root before the walk enters it, and of each one it does not enter.
    // #14812: `hidden` enters same-origin frames that are not shown too.
    function* walk(root, seen = null, hidden = false) {
      for (const el of root.nodeType === 1 ? [root, ...root.querySelectorAll("*")] : root.querySelectorAll("*")) {
        yield el;
        const inside = dom(el, "shadowRoot");
        if (inside) {
          seen?.entered(el, inside);
          yield* walk(inside, seen, hidden);
        } else seen?.unentered(el);
        if (el.localName !== "iframe" && el.localName !== "frame") continue;
        const visible = shown(el);
        if (!visible && !seen && !hidden) continue;
        let inner = null;
        try { inner = el.contentDocument; } catch { inner = null; }
        if ((visible || hidden) && inner) {
          seen?.entered(el, inner);
          yield* walk(inner, seen, hidden);
        } else seen?.skipped(inner, visible);
      }
    }
    const styleOf = el => el.ownerDocument.defaultView.getComputedStyle(el);
    // The shadow root of `el`; a closed one only where chrome.dom is, so never in a bare page.
    function rootOf(el) {
      const open = dom(el, "shadowRoot");
      if (open) return open;
      try { return globalThis.chrome?.dom?.openOrClosedShadowRoot?.(el) ?? null; } catch { return null; }
    }
    // #14812: the slot that draws `node`, or null. assignedSlot is null for a slot in a closed root, so such a root's
    // slots are asked for their nodes, once for each host.
    const closedSlots = new Map();
    function slotOf(node) {
      const host = dom(node, "parentElement"), slot = dom(node, "assignedSlot");
      if (slot || !host || dom(host, "shadowRoot")) return slot ?? null;
      if (!closedSlots.has(host)) {
        const root = rootOf(host);
        closedSlots.set(host, root && new Map([...root.querySelectorAll("slot")]
          .flatMap(slot => slot.assignedNodes().map(assigned => [assigned, slot]))));
      }
      return closedSlots.get(host)?.get(node) ?? null;
    }
    // The flat-tree parent of `node`; null for an unslotted child of a shadow host, which is never drawn.
    function above(node) {
      const slot = slotOf(node), parent = dom(node, "parentElement");
      return slot ?? (parent ? rootOf(parent) ? null : parent : hostOf(dom(node, "getRootNode")()));
    }
    // #14810: false when `el` is not rendered, where innerText answers the raw text of everything under it. An element
    // with display:contents has no box of its own, so its flat-tree parent answers; an unslotted one is never drawn.
    // `inside` asks for what stands directly in `el`: an element that skips its content is itself rendered (#14812).
    function rendered(el, inside = false, child = null) {
      let node = el;
      const shut = () => child && node.localName === "details" && !node.open && child !== node.querySelector(":scope > summary") &&
        node.ownerDocument.defaultView.getComputedStyle(node, "::details-content").contentVisibility !== "visible";
      while (node.ownerDocument?.defaultView && styleOf(node).display === "contents") {
        if (shut()) return false;
        const parent = above(node);
        if (!parent) return !dom(node, "parentElement");
        child = node;
        node = parent;
      }
      if (dom(node, "checkVisibility")?.() === false) return false;
      if (!inside && !child) return true;
      const css = styleOf(node);
      return !(css.contentVisibility === "hidden" && (/^(i?frame|fieldset|button)$/.test(node.localName) || !/^(inline|ruby|ruby-text|(inline-)?table|table-(row|(row|header|footer)-group))$/.test(css.display))) && !shut();
    }
    // #14810: false when a same-origin frame that holds `el` is not shown; the document inside cannot tell.
    function onPage(el) {
      const holder = node => node.ownerDocument?.defaultView?.frameElement;
      for (let frame = holder(el); frame; frame = holder(frame)) if (!shown(frame) || !rendered(frame, true)) return false;
      return true;
    }
    // #14810: true when a secret field holds `el`, through every shadow host and frame element above it:
    // node.contains stops at a shadow boundary, so redacted cannot see that field.
    function guarded(el) {
      for (let node = el; node;) {
        if (secret(node)) return true;
        node = dom(node, "parentElement") ?? hostOf(dom(node, "getRootNode")()) ?? node.ownerDocument.defaultView?.frameElement;
      }
      return false;
    }
    // #14812: SVG containers whose content is a definition, never drawn in place; innerText returns their text.
    const UNDRAWN = ["defs","symbol","clipPath","mask","pattern","marker"];
    const undrawn = UNDRAWN.map(name => name + " text").join(",");
    // #14812: the elements of `root` that a shown <use> draws, also through another one. <use> gives no text itself, so
    // the text of such an element comes where it is defined, as innerText gives it.
    const usedIn = new Map();
    function usedElements(root) {
      if (usedIn.has(root)) return usedIn.get(root);
      const found = new Set(), draws = use => rendered(use) && styleOf(use).visibility === "visible";
      const next = [...root.querySelectorAll("use")].filter(use => !use.closest(UNDRAWN.join()) && draws(use));
      for (const use of next) {
        const href = use.href?.baseVal ?? "", el = href.startsWith("#") ? root.getElementById(href.slice(1)) : null;
        if (!el || found.has(el)) continue;
        found.add(el);
        for (const inner of dom(el, "querySelectorAll")("use")) if (draws(inner)) next.push(inner);
      }
      usedIn.set(root, found);
      return found;
    }
    // The text of what is drawn of `node`, an SVG definition or an element in one.
    function usedText(node, whole) {
      const found = usedElements(dom(node, "getRootNode")());
      if (!found.size) return "";
      return found.has(node) ? rendered(node) ? shownText(node, whole) : "" : [...dom(node, "children")].map(el => usedText(el, whole)).join("");
    }
    // #14812: true when `el` is shown and holds text of its own that no read returned, because an off-screen
    // content-visibility:auto skips it. Asks only for the state; the text is neither read nor laid out for this.
    const returned = new WeakSet();
    function offscreen(el) {
      const text = [...dom(el, "childNodes")].find(node => node.nodeType === 3 && /\S/.test(node.data) && !returned.has(node));
      if (!text || ["textarea","canvas","iframe","object","audio","video"].includes(el.localName)) return false;
      const slot = slotOf(text);
      if (!slot && rootOf(el)) return false;
      let box = slot ?? el;
      while (box && styleOf(box).display === "contents") box = above(box);
      if (!box) return false;
      if (dom(box, "checkVisibility")?.({contentVisibilityAuto:true}) !== false) {
        // An element that skips its content is itself visible; then innerText leaves out what stands directly in it.
        // innerText is asked last: it builds the text of the whole subtree.
        if (styleOf(box).contentVisibility !== "auto") return false;
        const own = dom(el, "innerText");
        if (own === undefined) return false;
        const plain = string => string.replace(/\s+/g, "").toLowerCase();
        if (slot ? plain(own).includes(plain(text.data)) : own.trim()) return false;
      }
      return styleOf(slot ?? el).visibility === "visible" && rendered(slot ?? el, true, text) &&
        !dom(el, "closest")(UNDRAWN.join()) && !guarded(el) && onPage(el);
    }
    // The text `node` draws: its innerText, or drawnText where innerText is missing (an SVG) or holds undrawn text.
    // A secret field gives none unless `whole`: its drawn text is neither its innerText nor its textContent (#14812).
    function shownText(node, whole = false) {
      if (!whole && secret(node)) return "";
      const text = dom(node, "innerText");
      return text === undefined || dom(node, "querySelector")?.(undrawn) ? drawnText(node, whole) : text;
    }
    // #14810: the text drawn under `parent`, read node by node, since a shadow root has no innerText. The caller
    // removes what repeats a secret of any root, from the whole text of this one. `box` is the element that draws
    // `parent`: a shadow root's host, else `parent` itself.
    function drawnText(parent, whole = false, box = parent) {
      const css = styleOf(box), draws = node => whole || rendered(slotOf(node) ?? box, true, node);
      // #14812: `last` is the end of `out`, since looking into a growing string costs its whole length each time. `gap`:
      // white space without a box followed, as where a line wraps; it still parts the words beside it.
      let out = "", last = "", gap = false;
      const put = text => { if (text) { out += text; last = text.at(-1); } gap = false; };
      const inline = text => put(/\s/.test(last) ? text.trimStart() : gap && !/^\s/.test(text) ? " " + text : text);
      for (const node of dom(parent, "childNodes")) {
        const type = dom(node, "nodeType");
        if (type === 3) {
          const range = node.ownerDocument.createRange();
          range.selectNodeContents(node);
          const slot = slotOf(node);
          if ((slot ? styleOf(slot) : css).visibility !== "visible") continue;
          if (!range.getClientRects().length) {
            if (/\S/.test(last) && !/\S/.test(node.data) && (slot || parent.nodeType === 11 || !rootOf(parent)) && draws(node)) gap = true;
            continue;
          }
          if (!draws(node)) continue;
          if (!whole) returned.add(node);
          if (/^(pre|break)/.test(css.whiteSpace)) put(node.data); else inline(node.data.replace(/\s+/g, " "));
          continue;
        }
        if (type !== 1 || ["style","script","template","noscript"].includes(node.localName)) continue;
        if (UNDRAWN.includes(node.localName)) {
          const text = usedText(node, whole);
          if (text) inline(text);
          continue;
        }
        if (node.localName === "br") { put("\n"); continue; }
        const text = rendered(node) ? shownText(node, whole) : "";
        if (!text) continue;
        if (styleOf(node).display.startsWith("inline")) inline(text); else put((last && last !== "\n" ? "\n" : "") + text + "\n");
      }
      return out;
    }
    // Why: innerText holds neither a shadow root's own content nor a frame's document, so their text was missing from
    //   a read that looked complete (#14810).
    // What: the text of `scope` (else the body), then of each open shadow root and shown same-origin frame the walk
    //   enters, in walk order, each after a "<mark> [within <path> #<n>]" line: `path` as an entry's `within`, `n`
    //   counting these parts, `mark` the worker's random value, which the page cannot learn (#14812). Slotted text belongs to its host's document only. Undrawn text and secret fields are left out in
    //   every root. `omitted` counts what was not collected: `closed_shadow` roots (known only where chrome.dom is, so
    //   never in a bare page), `hidden_frame` and `unreadable_frame`, a shown frame or object not entered; pages.js
    //   replaces that last count when it read child frames too; `offscreen_text`, one for each element that
    //   offscreen() names. A scoped read reads no cross-origin frame, so it
    //   counts the hidden ones as well. Stops collecting past `max` characters.
    // Test: tests/extension/test_read_text_roots.py `test_each_entered_root_gives_its_text_once_after_a_marker`,
    //   `test_every_secret_stays_withheld_in_each_root`, `test_text_not_collected_is_counted_without_a_cut`,
    //   `test_text_skipped_off_screen_is_counted`.
    function pageText(scope, max) {
      const counts = {closed_shadow:0, hidden_frame:0, offscreen_text:0, unreadable_frame:0};
      const main = scope ?? document.body ?? document.documentElement; // #14812: an SVG document has no body.
      let text = main && rendered(main) && onPage(main) && !(scope && guarded(scope)) ?
        withheld(shownText(main) ?? "") : "", parts = 0;
      const add = (path, own) => {
        if (!own.trim()) return;
        text = text.trimEnd();
        text += (text ? "\n\n" : "") + (options.mark ? options.mark + " " : "") + "[within " + path + " #" + ++parts + "]\n" + own.trim();
      };
      const seen = {
        entered(el, root) {
          if (!onPage(el)) return;
          const host = hostOf(root);
          if (!host && !rendered(el, true)) { counts.hidden_frame++; return; } // Such as in a closed <details>.
          if (text.length > max || guarded(el)) return;
          const path = hops(el), at = (path ? path + "/" : "") + (host ? "shadow" : "iframe");
          const own = root.body ?? root.documentElement; // #14812: an SVG document has no body.
          if (!host) add(at, own && rendered(own) ? withheld(shownText(own)) : "");
          else if (rendered(el)) add(at, withheld(drawnText(root, false, el)));
        },
        unentered(el) {
          if (el.localName === "object") { if (el.contentWindow && shown(el)) counts.unreadable_frame++; return; }
          if (el === globalThis.trustyOverlay?.host) return; // #12983: our own marks are not the page's.
          const root = rootOf(el);
          if (root?.hasChildNodes() && styleOf(el).visibility === "visible" && rendered(el)) counts.closed_shadow++;
        },
        skipped(inner, visible) {
          if (visible) counts.unreadable_frame++;
          else if (inner ? (inner.body ?? inner.documentElement)?.hasChildNodes() : scope) counts.hidden_frame++;
        },
      };
      for (const el of walk(scope ?? document, seen)) if (offscreen(el)) counts.offscreen_text++;
      const omitted = Object.entries(counts).filter(([, count]) => count > 0).map(([kind, count]) => ({kind, count}));
      return {text, omitted};
    }
    // #11288: drop-named elements count once any walked node, light DOM, open shadow root or same-origin
    // frame, is draggable; the check covers the whole document, so a scoped read sees the same set.
    let reported = null;
    const semantic = el => {
      reported ??= [...walk(document)].some(node => node.matches("[draggable=true]")) ?
        selector + "," + DROP_NAMED : selector;
      return el.matches(reported);
    };
    // #11359 (F6): an element with an onclick attribute or a tabindex >= 0 is clickable, and so is one that sets
    // cursor:pointer itself (its parent's cursor differs), unless it sits inside a semantic control.
    const pointer = el => !!el && el.ownerDocument.defaultView.getComputedStyle(el).cursor === "pointer";
    const clickable = el => el.hasAttribute("onclick") || Number.parseInt(el.getAttribute("tabindex"), 10) >= 0 ||
      pointer(el) && !pointer(el.parentElement ?? el.getRootNode().host) && !el.parentElement?.closest(selector);
    const reports = el => semantic(el) || clickable(el);
    // Reported elements under `root` (itself included), in document order.
    const within = root => [...walk(root)].filter(el => reports(el) && shown(el));
    // CSS pixels from the element's box to the top viewport; 0 when they overlap. #11290: a box inside a
    // same-origin frame is shifted by each frame element's content-box offset up the chain.
    function distance(el) {
      let {left, right, top, bottom} = el.getBoundingClientRect();
      for (let frame = el.ownerDocument.defaultView?.frameElement; frame && el.ownerDocument !== document;) {
        const at = frame.getBoundingClientRect(), css = frame.ownerDocument.defaultView.getComputedStyle(frame);
        const dx = at.left + frame.clientLeft + parseFloat(css.paddingLeft);
        const dy = at.top + frame.clientTop + parseFloat(css.paddingTop);
        [left, right, top, bottom] = [left + dx, right + dx, top + dy, bottom + dy];
        el = frame;
        frame = frame.ownerDocument.defaultView?.frameElement;
      }
      return Math.hypot(Math.max(0, left - innerWidth, -right), Math.max(0, top - innerHeight, -bottom));
    }
    if (mode === "find") return find();
    // #11356: scope_ref, max_chars, viewport_only and include_text bound what a read returns.
    const scope = options.scope_ref == null ? null : resolve(options.scope_ref);
    if (options.scope_ref != null && !scope) return {error:"StaleElement"};
    const budget = Math.min(LIMIT, options.max_chars ?? LIMIT);
    // #11301: a cross-origin child frame's own viewport says nothing about the tab's, so its entries carry no
    // distance: they keep document order and viewport_only does not filter them.
    const far = options.frame === true ? () => 0 : distance;
    const ordered = within(scope ?? document).map((el, index) => ({el, index, far:far(el)}))
      .filter(c => !options.viewport_only || c.far === 0)
      .sort((a, b) => a.far - b.far || a.index - b.index);
    const result = {origin:location.origin, url:cut(location.href, 2048), title:cut(document.title, 200),
      text:"", elements:[], truncated:false};
    // #11284: with include_text, the text keeps up to half the budget before elements fill the rest.
    let text = "";
    if (options.include_text) {
      const found = pageText(scope, 65536);
      text = cut(found.text, 65536);
      if (found.omitted.length) result.text_omitted = found.omitted; // #14810
    }
    const share = Math.min(Math.floor(budget / 2), bytes(text) - 2);
    // Elements fill the budget nearest the viewport first, then return in document order.
    let used = bytes(result);
    const kept = [];
    for (const {el, index} of ordered) {
      if (kept.length === 500) { truncated = true; break; }
      const entry = describe(el), cost = bytes(entry) + 1;
      if (used + cost > budget - share) { truncated = true; break; }
      used += cost;
      kept.push([index, entry]);
    }
    result.elements = kept.sort((a, b) => a[0] - b[0]).map(([, entry]) => entry);
    result.text = text;
    for (let over = bytes(result) - budget; over > 0; over = bytes(result) - budget) {
      truncated = true;
      // #11356: text goes first, then elements, then the title and url, so the loop always ends.
      if (!result.text && result.elements.length) { result.elements.pop(); continue; }
      const key = ["text", "title", "url"].find(k => result[k]);
      if (!key) break;
      // #14810: the longest start that fits; one character can take several bytes, as each marker's line breaks do.
      const whole = result[key];
      let low = 0, high = whole.length - 1;
      while (low < high) {
        const middle = Math.ceil((low + high) / 2);
        result[key] = whole.slice(0, middle);
        if (bytes(result) <= budget) low = middle; else high = middle - 1;
      }
      result[key] = whole.slice(0, low);
    }
    result.truncated = truncated;
    return result;
  }
  // Why: the worker learns a tab's cross-origin child frames without the webNavigation permission (#11301).
  // What: injected into every frame (allFrames). `root` is true for the top frame and for a frame that its parent
  //   may not enter; only a root's read is reported, since a root's walk already covers its same-origin
  //   descendants. A root also lists `children`: the declared origins (from `src`) of the shown cross-origin
  //   http(s) frames its walk reaches, at most 50, for the denied list. Reads no page content.
  //   #14812: `place` says where this document sits: from the top down, each window's index in its parent, or "?" for
  //   a frame in a shadow tree, which its parent's index leaves out. A root also lists the `frames` in it and in the
  //   same-origin documents below it, closed shadow roots included: their `place`, `shown`, `boxed` (false under
  //   display:none), and `unread` for a shown one the read's walk reaches but cannot enter. `objects` counts the
  //   shown same-origin <object> documents, which no read enters. `drawn` is false when this document has no box.
  // Test: tests/js/frame_kinds.test.mjs; tests/extension/test_frames.mjs `a granted child frame is read with attribution`;
  //   tests/extension/test_read_text_frames.py `test_a_hidden_permitted_frame_gives_no_text`,
  //   `test_only_shown_frames_in_shadow_trees_give_text`.
  function pageFrames() {
    // #14814: null exactly when the document above may not enter this one, as its `contentDocument` is then. An address
    //   cannot tell: a srcdoc or about:blank document has the origin of its page and an address without one.
    let root = true;
    try { root = window.frameElement === null; } catch { /* No walk enters it. */ }
    const children = new Set(), frames = [];
    let objects = 0;
    const segment = (parent, view) => {
      for (let i = 0; i < parent.length; i++) if (parent[i] === view) return String(i);
      return "?";
    };
    const under = (place, last) => place ? place + "/" + last : last;
    const placeOf = view => view === view.top ? "" : under(placeOf(view.parent), segment(view.parent, view));
    const declared = el => {
      try {
        const url = new URL(el.getAttribute("src") || el.getAttribute("data") || "about:blank", el.ownerDocument.baseURI);
        return url.protocol === "https:" || url.protocol === "http:" ? url.origin : null;
      } catch { return null; } // An unparsable src names no origin.
    };
    const visible = el => el.getClientRects().length > 0 &&
      el.ownerDocument.defaultView.getComputedStyle(el).visibility === "visible";
    // `reached` is false where the read's walk does not go: a closed shadow root, a frame not shown, an <object>.
    function scan(node, view, place, reached) {
      for (const el of node.querySelectorAll("*")) {
        let closed = null;
        if (!el.shadowRoot) try { closed = globalThis.chrome?.dom?.openOrClosedShadowRoot?.(el); } catch { closed = null; }
        if (el.shadowRoot || closed) scan(el.shadowRoot ?? closed, view, place, reached && !closed);
        const tag = el.localName, frame = tag === "iframe" || tag === "frame";
        // An <embed> names no window, so only one in a shadow tree can be listed, under "?".
        const inside = el.contentWindow;
        if (!frame && !(tag === "object" && inside) && !(tag === "embed" && el.getRootNode() !== view.document)) continue;
        const boxed = el.getClientRects().length > 0, shows = visible(el);
        const at = under(place, inside ? segment(view, inside) : "?"), entry = {place:at, boxed,
          shown:shows && el.checkVisibility?.() !== false, origin:declared(el)}; // Not in a closed <details>.
        frames.push(entry);
        let inner = null;
        try { inner = el.contentDocument; } catch { inner = null; }
        if (inner) {
          if (!frame && reached && entry.shown) objects++;
          scan(inner, inner.defaultView, at, reached && frame && shows);
          continue;
        }
        if (!reached || !shows || tag === "embed") continue;
        entry.unread = true;
        if (frame && entry.origin) children.add(entry.origin);
      }
    }
    const place = placeOf(window);
    if (root) scan(document, window, place, true);
    return {origin:location.origin, url:location.href.slice(0, 2048), root, children:[...children].slice(0, 50),
      place, frames, objects, drawn:document.documentElement?.checkVisibility?.() !== false};
  }
  // In-page entry point for tests and the live check; the worker injects pageInspect itself.
  const pageRead = (reserve, options = {}) => pageInspect("read", reserve, options);
  const pageFind = options => pageInspect("find", 512, {role:null, name:null, text:null, within_ref:null, limit:10,
    ...options});
  return {pageInspect, pageRead, pageFind, pageFrames};
})();
