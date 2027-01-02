// Page operations for activation-code grants (#11239, docs/activation-codes.md).
// The worker loads this file with importScripts; tests load it into a page after pages_read.js, which holds
// the read (#11355). Top-level code touches no `chrome` API. The `page*` function declarations are injected by chrome.scripting.executeScript, so each one
// is self-contained: Chrome serializes the function source and runs it in the tab's isolated world.
if (!globalThis.TrustyPageRead && typeof importScripts === "function") importScripts("pages_read.js");
// #11371: tab emulation, which act() shares its debugger attachment with.
if (!globalThis.TrustyEmulation && typeof importScripts === "function") importScripts("emulation.js");
// #11808: actions inside cross-origin child frames.
if (!globalThis.TrustyFrameActs && typeof importScripts === "function") importScripts("pages_frames.js");
// #13486: the rendering timing observer (page_timing), under its own guard.
if (!globalThis.TrustyTiming && typeof importScripts === "function") importScripts("timing.js");
// #14102: extra request headers (page_headers), and what a capture hides of them; both before netcapture.js.
if (!globalThis.TrustyHeaderMasks && typeof importScripts === "function") importScripts("header_masks.js");
if (!globalThis.TrustyHeaders && typeof importScripts === "function") importScripts("headers.js");
// #14546, #11213: the checked reload of the network capture and the console read, before both.
if (!globalThis.TrustyReloadGate && typeof importScripts === "function") importScripts("reload_gate.js");
// #13580: the secret shapes masked in text, before netcapture.js; then the network capture (page_capture_network).
if (!globalThis.TrustySecretText && typeof importScripts === "function") importScripts("secret_text.js");
if (!globalThis.TrustyNetCapture && typeof importScripts === "function") importScripts("netcapture.js");
// #11213: the console read (page_console_read) and its text rules, which need netcapture.js.
if (!globalThis.TrustyConsoleText && typeof importScripts === "function") importScripts("console_text.js");
if (!globalThis.TrustyConsoleRead && typeof importScripts === "function") importScripts("console_read.js");
// #14053: the rich-text range replacement (page_replace_text), under its own guard.
if (!globalThis.TrustyPageText && typeof importScripts === "function") importScripts("pages_text.js");
// #12983: the user's Cancel on a tab, under its own guard.
if (!globalThis.TrustyCancel && typeof importScripts === "function") importScripts("cancel.js");
// #14813: commands fixed to the page the owner attached, under its own guard.
if (!globalThis.TrustyPin && typeof importScripts === "function") importScripts("pages_pin.js");
// #14814: the full DOM of an attached page (page_dom), under its own guard.
if (!globalThis.TrustyPageDom && typeof importScripts === "function") importScripts("pages_dom.js");
globalThis.TrustyPages = (() => {
  // #14813: a last argument `pin` is the address the owner attached; each function compares it in the task that acts.
  // Returns [origin, title, url, visibilityState] and changes nothing; the InjectionResult supplies the documentId.
  // #12440: visibilityState tells page_read the tab draws no frames (a background tab or a hidden window).
  function pageProbe() {
    return [location.origin, document.title, location.href.slice(0, 2048), document.visibilityState];
  }

  // Why: a trusted click must land only on the element a read of this document reported (#11294); the
  //   worker then drives real input at the point this returns.
  // What: resolves the ref through the registry pageInspect installs (StaleElement when the element changed
  //   or left the top document through any shadow host or frame, #11355, #11290), scrolls it to the viewport
  //   centre and returns the centre in top-frame CSS pixels, the space CDP Input.dispatchMouseEvent takes:
  //   inside a same-origin frame each frame element's content-box offset is added up the chain, as
  //   pageRead's distance() does. The centre is hit-tested in each root up to the top document (shadow root,
  //   then host; frame document, then frame element); any other element on top answers Obscured. The
  //   scroll is instant: CSS `scroll-behavior:smooth` would otherwise leave the rect read mid-scroll.
  // Test: tests/test_pages_dom.py `test_target_refuses_stale_refs_and_covered_points`,
  //   `test_target_reads_the_rect_after_an_instant_scroll_under_smooth_css`,
  //   `test_trusted_click_lands_inside_iframes_and_shadow_roots`.
  function pageTarget(ref, pin) {
    if (pin !== undefined && location.href !== pin) return {error:"DocumentChanged"}; // #14813
    const el = globalThis.__trustyBrowserRefs?.resolve?.(ref);
    if (!el) return {error:"StaleElement"};
    const atPoint = (root, x, y) => { // #12983: the element there without our own marks (indicator_content.js).
      const own = globalThis.trustyOverlay;
      return typeof own?.at === "function" ? own.at(root, x, y) : root?.elementFromPoint?.(x, y);
    };
    el.scrollIntoView({block:"center", inline:"center", behavior:"instant"});
    const box = el.getBoundingClientRect();
    let x = box.left + box.width / 2, y = box.top + box.height / 2;
    for (let node = el; ;) {
      const root = node.getRootNode(), hit = atPoint(root, x, y);
      if (!hit || !(hit === node || node.contains(hit))) return {error:"Obscured"};
      if (root.host) { node = root.host; continue; }
      const frame = root.defaultView?.frameElement;
      // #11808: the viewport size and URL let a cross-origin child's point be mapped onto its owner.
      if (!frame || root === document) return {ok:true, x, y, vw:innerWidth, vh:innerHeight, url:location.href};
      const at = frame.getBoundingClientRect(), css = frame.ownerDocument.defaultView.getComputedStyle(frame);
      x += at.left + frame.clientLeft + parseFloat(css.paddingLeft);
      y += at.top + frame.clientTop + parseFloat(css.paddingTop);
      node = frame;
    }
  }

  // Why: #12446: when another extension's frame keeps Chrome from lending the debugger,
  //   a click may still land as a page-script click. It is a scoped exception to #11294's trusted-only input,
  //   never the first path: act() runs it only after the trusted click was refused.
  // What: hit-tests the point in this document's CSS pixels, follows it down open shadow roots and into
  //   same-origin frames (taking off each frame's content-box offset), and clicks the deepest element with
  //   HTMLElement.click(), or a bubbling synthetic click on an element without one (SVG). The page sees
  //   isTrusted false. Nothing at the point answers Obscured; a frame whose document it cannot read answers
  //   FrameUnreachable. Either way nothing was clicked. Self-contained for injection.
  // Test: tests/extension/test_debugger_uat.py `test_another_extensions_frame_refuses_then_the_script_click_lands`.
  function pageScriptClick({x, y}, pin) {
    if (pin !== undefined && location.href !== pin) return {error:"DocumentChanged"}; // #14813
    const atPoint = (root, x, y) => { // #12983: the element there without our own marks (indicator_content.js).
      const own = globalThis.trustyOverlay;
      return typeof own?.at === "function" ? own.at(root, x, y) : root?.elementFromPoint?.(x, y);
    };
    let hit = atPoint(document, x, y);
    for (let depth = 0; hit && depth < 32; depth++) {
      const inner = atPoint(hit.shadowRoot, x, y);
      if (inner && inner !== hit) { hit = inner; continue; }
      if (!["iframe","frame"].includes(hit.localName)) break;
      let doc = null;
      try { doc = hit.contentDocument; } catch { /* cross-origin */ }
      if (!doc) return {error:"FrameUnreachable"};
      const at = hit.getBoundingClientRect(), css = hit.ownerDocument.defaultView.getComputedStyle(hit);
      x -= at.left + hit.clientLeft + parseFloat(css.paddingLeft);
      y -= at.top + hit.clientTop + parseFloat(css.paddingTop);
      hit = atPoint(doc, x, y);
    }
    if (!hit) return {error:"Obscured"};
    if (typeof hit.click === "function") hit.click();
    else hit.dispatchEvent(new MouseEvent("click", {bubbles:true, cancelable:true, composed:true, clientX:x, clientY:y}));
    return {ok:true};
  }

  // Why: a screenshot must record which viewport it shows, and a coordinate action must see the same one (#11211).
  // What: returns the top viewport's CSS size, devicePixelRatio and scroll. Self-contained for injection.
  // Test: live check; the broker's mapping is `image_pixels_map_to_css_at_1x_2x_and_zoomed`.
  function pageView(pin) {
    if (pin !== undefined && location.href !== pin) return {error:"DocumentChanged"}; // #14813
    return {ok:true, metrics:{css_width:innerWidth, css_height:innerHeight, device_pixel_ratio:devicePixelRatio,
      scroll_x:scrollX, scroll_y:scrollY}};
  }

  // Why: page_type_at types into whatever its click focused, which must be the element the click hit (#12246).
  // What: runs in the lease's top document. Follows the focused element down shadow roots (closed ones through
  //   chrome.dom) and down each frame owner whose document it can read (a same-origin iframe, frame or object).
  //   Focus on a frame owner whose document it cannot read (a cross-origin child, an embed, a fencedframe)
  //   answers NotTypable, as does any exception: typing into cross-origin child frames is not supported yet.
  //   The element at `point` (top viewport CSS pixels), followed down the same shadow roots and readable frames,
  //   must be the focused element or inside it, or sit in a label whose control is focused, or sit under a
  //   delegatesFocus shadow host whose tree holds the focus; otherwise NotTypable. Any field type, a secret
  //   field included, answers ok (#12437). Self-contained for injection.
  // Test: tests/extension/test_secret_fields.py `test_focus_check_accepts_the_focused_field`,
  //   `test_focus_inside_an_object_document_is_accepted`, `test_focus_on_an_unreadable_frame_owner_refuses`,
  //   `test_focus_that_does_not_hold_the_click_point_refuses`; tests/js/pages.test.mjs
  //   `page_type_at sends only the click point to the focus check and relays its refusal`,
  //   `page_type_at refuses when the focus does not hold the click point`,
  //   `page_type_at types after a click on a label's text`,
  //   `page_type_at types after a click in a delegatesFocus host's padding`,
  //   `page_type_at refuses when a wrapper forwards focus by script`.
  // #14813: with `pin`, `text` is typed here, in the task that checked the address, not by a later CDP command.
  function pageFocus(point, text, pin) {
    if (pin !== undefined && location.href !== pin) return {error:"DocumentChanged"}; // #14813
    // #12437: the refusal no longer names an origin; it named the site to grant.
    const unknown = {error:"NotTypable"};
    try {
      // A closed shadow root is reachable only through chrome.dom in the extension's isolated world.
      const rootOf = el => el?.shadowRoot ?? globalThis.chrome?.dom?.openOrClosedShadowRoot?.(el) ?? null;
      // #12246: every element that can hold a nested document, by tag or by interface.
      const OWNERS = ["HTMLIFrameElement","HTMLFrameElement","HTMLObjectElement","HTMLEmbedElement","HTMLFencedFrameElement"];
      const owner = el => {
        const view = el.ownerDocument?.defaultView;
        return ["iframe","frame","object","embed","fencedframe","portal"].includes(el.localName) ||
          "contentWindow" in el || OWNERS.some(name => typeof view?.[name] === "function" && el instanceof view[name]);
      };
      let node = document.activeElement;
      for (;;) {
        if (!node) return unknown;
        const root = rootOf(node);
        if (root?.activeElement) { node = root.activeElement; continue; }
        if (!owner(node)) break;
        const inner = node.contentDocument;
        if (!inner) return unknown;
        node = inner.activeElement;
      }
      // #12246: the click point's element, followed down the same chain; a focus that lags the click (into an
      //   out-of-process child) or moved after it does not contain that element, and refuses.
      const atPoint = (root, x, y) => { // #12983: the element there without our own marks (indicator_content.js).
        const own = globalThis.trustyOverlay;
        return typeof own?.at === "function" ? own.at(root, x, y) : root?.elementFromPoint?.(x, y);
      };
      let x = point?.x, y = point?.y;
      let hit = Number.isFinite(x) && Number.isFinite(y) ? atPoint(document, x, y) : null;
      for (;;) {
        if (!hit) return unknown;
        const inner = atPoint(rootOf(hit), x, y);
        if (inner && inner !== hit) { hit = inner; continue; }
        if (!owner(hit)) break;
        const doc = hit.contentDocument;
        if (!doc) return unknown;
        const box = hit.getBoundingClientRect(), css = hit.ownerDocument.defaultView.getComputedStyle(hit);
        x -= box.left + hit.clientLeft + parseFloat(css.paddingLeft);
        y -= box.top + hit.clientTop + parseFloat(css.paddingTop);
        if (!Number.isFinite(x) || !Number.isFinite(y)) return unknown;
        hit = atPoint(doc, x, y);
      }
      // #12246: true when the composed path up from `from`, across shadow roots, reaches `to`.
      const holds = (from, to) => {
        let n = from;
        while (n && n !== to) n = n.nodeType === 11 ? n.host : n.parentNode;
        return n === to;
      };
      // #12246: two clicks move focus off the hit by design: a label's text focuses its control, and a click in
      //   a delegatesFocus host's tree focuses inside that tree. Any other mismatch refuses.
      const forwarded = () => {
        if (hit.closest?.("label")?.control === node) return true;
        for (let n = hit; n; n = n.nodeType === 11 ? n.host : n.parentNode) {
          const root = n.nodeType === 1 ? rootOf(n) : null;
          if (root?.delegatesFocus === true && holds(node, root)) return true;
        }
        return false;
      };
      if (!holds(hit, node) && !forwarded()) return unknown;
      if (pin === undefined) return {ok:true};
      return !text || node.ownerDocument.execCommand("insertText", false, text) ? {ok:true} : unknown;
    } catch {
      return unknown;
    }
  }

  // Why: a drag must start and end on elements a read of this document reported (#11288).
  // What: resolves both refs through the read registry (StaleElement when either does not resolve, including
  //   one that left the top document through a shadow host or frame), then dispatches dragstart, drag and
  //   dragend on the source and dragenter, dragover and drop on the target, sharing one DataTransfer. The drop
  //   fires only when the target cancels dragover (the HTML drop-target rule); otherwise dragleave fires. A
  //   cancelled dragstart ends the drag at once. The events are synthetic (isTrusted false); see #11312.
  // Test: tests/test_pages_dom.py `test_drag_fires_the_drag_sequence_and_drops`,
  //   `test_drag_reaches_a_draggable_inside_an_open_shadow_root`.
  function pageDrag(ref, target, pin) {
    if (pin !== undefined && location.href !== pin) return {error:"DocumentChanged"}; // #14813
    const resolve = globalThis.__trustyBrowserRefs?.resolve;
    const source = resolve?.(ref), sink = resolve?.(target);
    if (!source || !sink) return {error:"StaleElement"};
    if (source === sink || source.contains(sink)) return {error:"NotDraggable"};
    const point = el => {
      el.scrollIntoView({block:"center", inline:"center"});
      const box = el.getBoundingClientRect();
      return {bubbles:true, cancelable:true, composed:true, view:el.ownerDocument.defaultView,
        clientX:box.left + box.width / 2, clientY:box.top + box.height / 2};
    };
    const data = new DataTransfer();
    data.effectAllowed = "all";
    const fire = (el, kind, at, cancelable = true) =>
      el.dispatchEvent(new DragEvent(kind, {...at, cancelable, dataTransfer:data}));
    const from = point(source);
    source.dispatchEvent(new PointerEvent("pointerdown", from));
    source.dispatchEvent(new MouseEvent("mousedown", from));
    if (!fire(source, "dragstart", from)) return {ok:true, dropped:false};
    fire(source, "drag", from);
    const to = point(sink);
    fire(sink, "dragenter", to);
    data.dropEffect = "move";
    const accepted = !fire(sink, "dragover", to);
    if (pin !== undefined && location.href !== pin) return {error:"PageMoved"}; // #14813: a handler left the page.
    if (accepted) fire(sink, "drop", to);
    else {
      data.dropEffect = "none";
      fire(sink, "dragleave", to, false);
    }
    fire(source, "dragend", to, false);
    return {ok:true, dropped:accepted};
  }

  // Why: page_type and page_press must reach the page as keystrokes: handlers listen for keydown, and a
  //   form submits on Enter (#11286). Synthetic key events carry no default action, so this emulates it.
  // What: action "type" checks that `ref` is a supported editable target (else NotEditable), focuses it,
  //   selects its content and presses each character of `input` ("\n" or "\r" is Enter, "\t" is Tab).
  //   Action "press" focuses `ref` when given (null keeps the focused element) and presses
  //   `input.key` with `input.modifiers`. Each press fires modifier keydowns, keydown, keypress (printable
  //   keys and Enter without Control or Meta), the default action unless a handler cancelled, keyup, then
  //   modifier keyups. Self-contained: Chrome serializes this one function into the page.
  //   Text a maxlength cut answers ok with truncated, typed and accepted; text a cancelled beforeinput
  //   refused answers TextDropped with typed, accepted and entered (#11352).
  //   #14340: "type" into a date, time, datetime-local, month, week, color or range input sets its value in one
  //   step (native, below) and returns a Promise; any field inside a disabled fieldset answers NotEditable.
  // Test: tests/test_pages_dom.py `test_type_emits_key_events_and_enter_submits_the_form`,
  //   `test_type_reports_text_dropped_by_maxlength_or_a_cancelled_beforeinput`,
  //   `test_press_tab_and_shift_tab_follow_the_focus_order`,
  //   `test_press_edits_fields_and_honours_chords_and_prevent_default`,
  //   `test_type_sets_values_and_refuses_non_editable`.
  //   #12437: a secret field (computed type password, or an autocomplete token of SECRET below, #14496,
  //   on the field or its editing host) types like any other field, with no
  //   grant. The check runs before focus, after focus and before every key into the node the key would
  //   reach: a TextDropped reply that touched a secret field carries an empty `entered`, and focus on a frame
  //   owner whose document is unreadable answers NotTypable, for a press and for a typed key that would reach it.
  // Test: tests/extension/test_secret_fields.py `test_typing_into_a_secret_field_needs_no_grant`,
  //   `test_a_tab_into_a_secret_field_keeps_typing`, `test_a_character_press_into_a_secret_field_needs_no_grant`.
  function pageKeys(ref, action, input, pin) {
    // #14813: a key's handler can leave the attached page; the next key, and this key's own effect, do not follow it.
    const LEFT = {}, left = () => pin !== undefined && location.href !== pin;
    let keyed = false;
    if (left()) return {error:"DocumentChanged"};
    let el = null;
    if (ref !== null) {
      el = globalThis.__trustyBrowserRefs?.resolve?.(ref);
      if (!el) return {error:"StaleElement"};
    }
    const KINDS = ["text","search","email","url","tel","password","number"];
    // #14340: these fields hold a value, not typed text: every partial value sanitizes to "", so `native` sets them.
    const VALUES = ["date","time","datetime-local","month","week","color","range"];
    const typeOf = node => (node.getAttribute("type") || "text").toLowerCase();
    const isField = node => node?.localName === "textarea" || (node?.localName === "input" && KINDS.includes(typeOf(node)));
    // #14340: one check for every field; `:disabled` also matches a field inside a disabled fieldset.
    const editable = node => !node.matches(":disabled") && !node.readOnly;
    const writable = node => (isField(node) || node?.isContentEditable === true) && editable(node);
    // #12246: the secret-field classifier; keep it identical to pageInspect's copy, and SECRET to pages_text.js's too.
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
    const BLOCKED = {};
    let touchedSecret = false;
    // #12246: a frame owner whose document this one cannot read (a cross-origin child, an embed, a
    //   fencedframe) holds focus this function cannot reach; no key goes there.
    const OWNERS = ["HTMLIFrameElement","HTMLFrameElement","HTMLObjectElement","HTMLEmbedElement","HTMLFencedFrameElement"];
    const unreadableOwner = node => {
      if (!node || node.nodeType !== 1) return false;
      const view = node.ownerDocument?.defaultView;
      const owner = ["iframe","frame","object","embed","fencedframe","portal"].includes(node.localName) ||
        "contentWindow" in node || OWNERS.some(name => typeof view?.[name] === "function" && node instanceof view[name]);
      if (!owner) return false;
      try { return !node.contentDocument; } catch { return true; }
    };
    // #12437: a secret field no longer refuses; it only marks the reply so `entered` stays empty.
    const guard = node => {
      if (unreadableOwner(node)) throw BLOCKED;
      if (secret(node)) touchedSecret = true;
    };
    const notTypable = () => ({error:"NotTypable"});
    // #14340: a value field takes its value in one step, before any focus or key event.
    if (action === "type" && el?.localName === "input" && VALUES.includes(typeOf(el))) return native(el, input);
    if (action === "type" && !writable(el)) return {error:"NotEditable"};
    if (action === "type") { try { guard(el); } catch (error) { if (error === BLOCKED) return notTypable(); throw error; } }
    const NAMED = {Enter:["Enter",13], Tab:["Tab",9], Escape:["Escape",27], Backspace:["Backspace",8],
      Delete:["Delete",46], ArrowUp:["ArrowUp",38], ArrowDown:["ArrowDown",40], ArrowLeft:["ArrowLeft",37],
      ArrowRight:["ArrowRight",39], Home:["Home",36], End:["End",35], PageUp:["PageUp",33], PageDown:["PageDown",34]};
    const MODS = {Control:["ControlLeft",17,"ctrlKey"], Alt:["AltLeft",18,"altKey"],
      Shift:["ShiftLeft",16,"shiftKey"], Meta:["MetaLeft",91,"metaKey"]};
    const raw = new Map(), dirty = new Set();
    // #11352: text a maxlength cut or a cancelled beforeinput refused, so the reply never claims it landed.
    const drops = {cut:false, cancelled:false, typed:0, entered:""};
    let whole = null;
    const describe = (key, shift) => {
      if (key === "Space" || key === " ") return {key:" ", code:"Space", keyCode:32, text:" "};
      if (NAMED[key]) return {key, code:NAMED[key][0], keyCode:NAMED[key][1]};
      const text = shift && /^[a-z]$/.test(key) ? key.toUpperCase() : key, upper = text.toUpperCase();
      if (/^[A-Z]$/.test(upper)) return {key:text, code:"Key" + upper, keyCode:upper.charCodeAt(0), text};
      if (/^[0-9]$/.test(text)) return {key:text, code:"Digit" + text, keyCode:text.charCodeAt(0), text};
      return {key:text, code:"", keyCode:0, text};
    };
    const fire = (node, type, d, flags) => node.dispatchEvent(new KeyboardEvent(type, {...flags, key:d.key, code:d.code,
      keyCode:type === "keypress" ? (d.text ?? "\r").codePointAt(0) : d.keyCode, which:d.keyCode,
      charCode:type === "keypress" ? (d.text ?? "\r").codePointAt(0) : 0,
      bubbles:true, cancelable:true, composed:true, view:node.ownerDocument.defaultView}));
    // The key's next target: the element focus moved to during `step`, else the current one.
    const follow = (node, step) => {
      const before = document.activeElement, result = step();
      const now = document.activeElement;
      if (now !== before) node = now && now !== document.body ? now : document.body;
      else if (!node.isConnected) node = document.body;
      return [node, result];
    };
    const selectable = node => { try { return node.selectionStart !== null; } catch { return false; } };
    // email and number inputs have no selection API and sanitize partial text, so keep the typed text.
    const current = node => selectable(node) ? node.value : raw.get(node) ?? node.value;
    const span = node => {
      if (whole === node) return [0, current(node).length];
      if (selectable(node)) return [node.selectionStart, node.selectionEnd];
      return [current(node).length, current(node).length];
    };
    // Replaces [from, to) of a field's value through the native setter, so framework value trackers see it.
    function edit(node, from, to, data, inputType) {
      const value = current(node), next = value.slice(0, from) + data + value.slice(to);
      if (data) drops.typed += [...data].length;
      if (data && node.maxLength >= 0 && next.length > node.maxLength) { drops.cut = true; return; }
      if (!node.dispatchEvent(new InputEvent("beforeinput", {bubbles:true, cancelable:true, composed:true,
        inputType, data:data || null}))) { if (data) drops.cancelled = true; return; }
      drops.entered += data;
      const proto = node.localName === "textarea" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      Object.getOwnPropertyDescriptor(proto, "value").set.call(node, next);
      raw.set(node, next);
      whole = null;
      try { node.setSelectionRange(from + data.length, from + data.length); } catch { /* email, number */ }
      node.dispatchEvent(new InputEvent("input", {bubbles:true, composed:true, inputType, data:data || null}));
      dirty.add(node);
    }
    function insert(node, data) {
      if (!writable(node)) return;
      guard(node); // #12246: focus may have moved during the key's handlers.
      if (node.isContentEditable) { node.ownerDocument.execCommand("insertText", false, data); return; }
      const [from, to] = span(node);
      edit(node, from, to, data, "insertText");
    }
    function remove(node, backward) {
      if (!writable(node)) return;
      if (node.isContentEditable) { node.ownerDocument.execCommand(backward ? "delete" : "forwardDelete"); return; }
      let [from, to] = span(node);
      if (from === to) { if (backward) from = Math.max(0, from - 1); else to = Math.min(current(node).length, to + 1); }
      if (from !== to) edit(node, from, to, "", backward ? "deleteContentBackward" : "deleteContentForward");
    }
    function commit(node) {
      if (dirty.delete(node)) node.dispatchEvent(new Event("change", {bubbles:true}));
    }
    function caret(node, key, extend) {
      if (node.isContentEditable) {
        const [direction, unit] = {ArrowLeft:["backward","character"], ArrowRight:["forward","character"],
          ArrowUp:["backward","line"], ArrowDown:["forward","line"], Home:["backward","lineboundary"],
          End:["forward","lineboundary"], PageUp:["backward","paragraphboundary"],
          PageDown:["forward","paragraphboundary"]}[key];
        getSelection().modify(extend ? "extend" : "move", direction, unit);
        return;
      }
      let start, end;
      try { start = node.selectionStart; end = node.selectionEnd; } catch { return; }
      if (start === null) return;
      const value = node.value, back = node.selectionDirection === "backward";
      const head = extend ? (back ? start : end) : (["ArrowLeft","ArrowUp","Home","PageUp"].includes(key) ? start : end);
      const lineStart = value.lastIndexOf("\n", head - 1) + 1, lineEnd = (value.indexOf("\n", head) + 1 || value.length + 1) - 1;
      let to = head;
      if (key === "ArrowLeft") to = extend || start === end ? Math.max(0, head - 1) : start;
      else if (key === "ArrowRight") to = extend || start === end ? Math.min(value.length, head + 1) : end;
      else if (key === "Home") to = lineStart;
      else if (key === "End") to = lineEnd;
      else if (key === "PageUp" || (key === "ArrowUp" && lineStart === 0)) to = 0;
      else if (key === "PageDown" || (key === "ArrowDown" && lineEnd === value.length)) to = value.length;
      else if (key === "ArrowUp") {
        const above = lineStart >= 2 ? value.lastIndexOf("\n", lineStart - 2) + 1 : 0;
        to = Math.min(above + head - lineStart, lineStart - 1);
      } else {
        const below = lineEnd + 1, belowEnd = (value.indexOf("\n", below) + 1 || value.length + 1) - 1;
        to = Math.min(below + head - lineStart, belowEnd);
      }
      const anchor = extend ? (back ? end : start) : to;
      node.setSelectionRange(Math.min(anchor, to), Math.max(anchor, to), to < anchor ? "backward" : "forward");
    }
    // Sequential focus order: positive tabindex ascending, then tabindex 0 in document order.
    // An editing host is tabbable though Chromium reports tabIndex -1 for it without a tabindex attribute.
    const tabIndexOf = n => n.hasAttribute("tabindex") || !n.isContentEditable || n.parentElement?.isContentEditable
      ? n.tabIndex : 0;
    function moveFocus(from, step) {
      const all = [...document.querySelectorAll("a[href],area[href],button,input,select,textarea,iframe,summary," +
        "[tabindex],[contenteditable]")].filter(n => tabIndexOf(n) >= 0 && !n.matches(":disabled") && !n.closest("[inert]") &&
        !(n.localName === "input" && typeOf(n) === "hidden") && n.getClientRects().length > 0 &&
        getComputedStyle(n).visibility === "visible" && !(n.localName === "input" && typeOf(n) === "radio" &&
        n.name && !n.checked && [...document.getElementsByName(n.name)].some(r => r !== n && r.form === n.form &&
        typeOf(r) === "radio" && (r.checked || r.compareDocumentPosition(n) & Node.DOCUMENT_POSITION_FOLLOWING))));
      const order = [...all.filter(n => tabIndexOf(n) > 0).sort((a, b) => tabIndexOf(a) - tabIndexOf(b)),
        ...all.filter(n => tabIndexOf(n) === 0)];
      if (!order.length) return;
      let at = order.indexOf(from), next;
      if (at >= 0) next = order[(at + step + order.length) % order.length];
      else if (from === document.body) next = step > 0 ? order[0] : order.at(-1);
      else {
        const after = order.filter(n => from.compareDocumentPosition(n) & Node.DOCUMENT_POSITION_FOLLOWING);
        next = step > 0 ? after[0] ?? order[0] : order.filter(n => !after.includes(n)).at(-1) ?? order.at(-1);
      }
      commit(from);
      next.focus();
      if (isField(next)) try { next.setSelectionRange(0, next.value.length); } catch { /* email, number */ }
    }
    function submitFrom(node) {
      const form = node.form;
      if (!form) return;
      const controls = [...form.elements];
      const button = controls.find(n => (n.localName === "button" && n.type === "submit") ||
        (n.localName === "input" && ["submit","image"].includes(typeOf(n))));
      if (button) { if (!button.disabled) button.click(); return; }
      const blocking = ["text","search","email","url","tel","password","number","date","month","week","time","datetime-local"];
      if (controls.filter(n => n.localName === "input" && blocking.includes(typeOf(n))).length <= 1) form.requestSubmit();
    }
    // The browser's default action for one unprevented key; returns work that runs after keyup, if any.
    function defaultAction(node, d, flags) {
      const activates = node.localName === "button" || node.localName === "summary" || (node.localName === "input" &&
        ["submit","button","reset","image","checkbox","radio"].includes(typeOf(node)));
      if ((flags.ctrlKey || flags.metaKey) && d.key.toLowerCase() === "a") {
        if (isField(node)) { whole = node; try { node.setSelectionRange(0, node.value.length); } catch { /* email, number */ } }
        else getSelection().selectAllChildren(node.isContentEditable ? node : document.body);
      } else if (d.text !== undefined && !flags.ctrlKey && !flags.metaKey) {
        if (writable(node)) insert(node, d.text);
        else if (d.text === " " && activates) return () => node.click();
        else if (d.text === " ") document.scrollingElement?.scrollBy(0, (flags.shiftKey ? -0.875 : 0.875) * innerHeight);
      } else if (d.key === "Enter") {
        if (node.localName === "textarea" && writable(node)) insert(node, "\n");
        else if (node.isContentEditable) document.execCommand(flags.shiftKey ? "insertLineBreak" : "insertParagraph");
        else if (node.localName === "input" && !activates) { commit(node); submitFrom(node); }
        else if (activates && !["checkbox","radio"].includes(typeOf(node)) || (node.localName === "a" && node.href)) node.click();
        else if (["checkbox","radio"].includes(typeOf(node))) submitFrom(node);
      } else if (d.key === "Tab") moveFocus(node, flags.shiftKey ? -1 : 1);
      else if (d.key === "Backspace" || d.key === "Delete") remove(node, d.key === "Backspace");
      else if (d.key.startsWith("Arrow") || ["Home","End","PageUp","PageDown"].includes(d.key)) {
        if (isField(node) || node.isContentEditable) caret(node, d.key, flags.shiftKey);
        else {
          const page = 0.875 * innerHeight, s = document.scrollingElement;
          const [x, y] = {ArrowUp:[0,-40], ArrowDown:[0,40], ArrowLeft:[-40,0], ArrowRight:[40,0],
            PageUp:[0,-page], PageDown:[0,page]}[d.key] || [0, 0];
          if (d.key === "Home") s?.scrollTo(s.scrollLeft, 0);
          else if (d.key === "End") s?.scrollTo(s.scrollLeft, s.scrollHeight);
          else s?.scrollBy(x, y);
        }
      }
      return null;
    }
    function pressOne(key, modifiers, start) {
      const flags = {ctrlKey:false, altKey:false, shiftKey:false, metaKey:false};
      const held = ["Control","Alt","Shift","Meta"].filter(m => modifiers.includes(m));
      let node = start, go, after = null;
      const stay = () => { if (left()) throw LEFT; };
      stay();
      keyed = true;
      for (const m of held) {
        flags[MODS[m][2]] = true;
        [node] = follow(node, () => fire(node, "keydown", {key:m, code:MODS[m][0], keyCode:MODS[m][1]}, flags));
      }
      const d = describe(key, flags.shiftKey);
      // #12246: a character key never reaches an unreadable frame owner, not even as a keydown.
      if (d.text !== undefined && !flags.ctrlKey && !flags.metaKey) guard(node);
      [node, go] = follow(node, () => fire(node, "keydown", d, flags));
      // #12246 review: a keydown handler may move focus before keypress.
      if (d.text !== undefined && !flags.ctrlKey && !flags.metaKey) guard(node);
      if (go && (d.text !== undefined || d.key === "Enter") && !flags.ctrlKey && !flags.metaKey) {
        [node, go] = follow(node, () => fire(node, "keypress", d, flags));
      }
      stay();
      if (go) [node, after] = follow(node, () => defaultAction(node, d, flags));
      if (left()) return node; // #14813: the key did it; its keyup belongs to no page the owner attached.
      [node] = follow(node, () => fire(node, "keyup", d, flags));
      if (after) [node] = follow(node, after);
      for (const m of held.reverse()) {
        flags[MODS[m][2]] = false;
        [node] = follow(node, () => fire(node, "keyup", {key:m, code:MODS[m][0], keyCode:MODS[m][1]}, flags));
      }
      return node;
    }
    if (el && typeof el.focus === "function") el.focus();
    const active = document.activeElement;
    // #11808: focus inside a cross-origin child frame is unreachable from here; the keys would land on the
    //   <iframe> element itself. A press there needs the child's frame-scoped ref.
    // #12246: any frame owner this document cannot read refuses NotTypable.
    if (!el && unreadableOwner(active)) return notTypable();
    let node = el ?? (active && active !== document.body ? active : document.body);
    // The reply: ok (with the counts when maxlength cut the text), or TextDropped when a page handler refused text.
    const outcome = () => {
      const accepted = [...drops.entered].length;
      // #12246: text that reached a secret field never comes back in a reply.
      const entered = touchedSecret ? "" : drops.entered.slice(0, 8192);
      if (drops.cancelled) return {error:"TextDropped", typed:drops.typed, accepted, entered};
      return drops.cut ? {ok:true, truncated:true, typed:drops.typed, accepted} : {ok:true};
    };
    try {
      if (action === "press") {
        pressOne(input.key, input.modifiers, node);
        return outcome();
      }
      guard(el); // #12246: the re-check after focus; a focus handler may have changed the field.
      typeInto();
    } catch (error) {
      if (error === BLOCKED) return notTypable();
      if (error === LEFT) return {error:keyed ? "PageMoved" : "DocumentChanged"};
      throw error;
    }
    return outcome();
    // "type": the text replaces the element's content, as one keystroke per character.
    function typeInto() {
      if (el.isContentEditable) {
        // #11290: an element inside an iframe is selected and edited through its own document.
        const doc = el.ownerDocument, range = doc.createRange();
        range.selectNodeContents(el);
        doc.getSelection().removeAllRanges();
        doc.getSelection().addRange(range);
        if (!input) doc.execCommand("delete");
      } else {
        whole = el;
        if (!input) edit(el, 0, el.value.length, "", "deleteContentBackward");
      }
      const chars = [...input];
      for (let i = 0; i < chars.length; i++) {
        const ch = chars[i];
        if (ch === "\r" && chars[i + 1] === "\n") continue;
        const key = ch === "\n" || ch === "\r" ? "Enter" : ch === "\t" ? "Tab" : ch;
        node = pressOne(key, /^[A-Z]$/.test(ch) ? ["Shift"] : [], node);
      }
      for (const touched of [...dirty]) commit(touched);
    }
    // Why: #14340: a date, time, datetime-local, month, week, color or range input sanitizes each partial value
    //   to "" and has no selection, so key emulation cannot set it.
    // What: refuses with no event: NotEditable for a disabled (own attribute or fieldset) or readonly field, or a
    //   type this browser does not implement; InvalidValue with `cause` malformed, below_min, above_max or
    //   step_mismatch, judged on a detached probe input carrying the field's type, min, max, step and value
    //   attribute (the step base). "" clears a date-like field and is malformed for color and range. A value the
    //   field already holds fires nothing. Otherwise it focuses, checks again, sets the value through the native
    //   setter, dispatches input then change, and settles after one microtask and one 0 ms task. The reply carries
    //   `native` and the field's value then (`secret` instead of the value for a secret field); a field gone by
    //   then answers ValueUnconfirmed. A page that reverts the value later than the settle is not seen.
    // Test: tests/extension/test_native_values.py `test_each_value_type_is_set`,
    //   `test_each_cause_refuses_with_no_event`, `test_disabled_fieldset_and_readonly_refuse_with_no_event`,
    //   `test_a_react_date_field_keeps_the_value`, `test_a_revert_is_reported`,
    //   `test_a_secret_value_field_never_echoes_its_value`.
    function native(node, text) {
      const kind = typeOf(node);
      if (!editable(node)) return {error:"NotEditable"};
      const probe = node.ownerDocument.createElement("input");
      probe.type = kind;
      if (probe.type !== kind) return {error:"NotEditable"};
      for (const name of ["min","max","step","value"]) {
        const attr = node.getAttribute(name);
        if (attr !== null) probe.setAttribute(name, attr);
      }
      probe.value = text;
      const invalid = cause => ({error:"InvalidValue", cause});
      if (kind === "color") {
        if (!/^#[0-9a-f]{6}$/i.test(text)) return invalid("malformed");
      } else if (kind === "range") {
        // The HTML valid floating-point number; a range sanitizes its value, so no validity flag is ever set.
        const FLOAT = /^-?(?:[0-9]+(?:\.[0-9]+)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$/;
        const number = s => FLOAT.test(s ?? "") && Number.isFinite(parseFloat(s)) ? parseFloat(s) : null;
        const wanted = number(text);
        if (wanted === null) return invalid("malformed");
        if (wanted < (number(probe.getAttribute("min")) ?? 0)) return invalid("below_min");
        if (wanted > (number(probe.getAttribute("max")) ?? 100)) return invalid("above_max");
        if (parseFloat(probe.value) !== wanted) return invalid("step_mismatch");
      } else if (text !== "") {
        if (probe.value === "") return invalid("malformed");
        if (probe.validity.rangeUnderflow) return invalid("below_min");
        if (probe.validity.rangeOverflow) return invalid("above_max");
        if (probe.validity.stepMismatch) return invalid("step_mismatch");
      }
      const next = text === "" ? "" : probe.value;
      // #12246: a secret field's value never comes back, as in a read.
      const report = () => secret(node) ? {ok:true, native:true, secret:true}
        : {ok:true, native:true, value:node.value.slice(0, 8192)};
      if (node.value === next) return report();
      node.focus();
      if (left()) return {error:"PageMoved"};
      // A focus handler may have removed, retyped, disabled or locked the field.
      if (!node.isConnected || typeOf(node) !== kind || !editable(node)) return {error:"NotEditable"};
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(node, next);
      node.dispatchEvent(new Event("input", {bubbles:true, composed:true}));
      node.dispatchEvent(new Event("change", {bubbles:true}));
      return new Promise(resolve => queueMicrotask(() => setTimeout(resolve, 0)))
        .then(() => node.isConnected ? report() : {error:"ValueUnconfirmed"});
    }
  }

  // Why: offscreen content and infinite-scroll feeds load only when the page scrolls, and an agent needs
  //   to know when a feed has stopped growing (#11291).
  // What: `to` "down"/"up" scrolls the document by 90% of the viewport, "top"/"bottom" to an end, and
  //   "element" brings `ref` (StaleElement when its element changed) to the centre. It then waits up to
  //   `waitMs` for added nodes, returning 150 ms after they stop. The view reports the scroll position,
  //   whether the document grew and whether it now sits at the bottom. Refs stay valid: no read runs.
  // Test: tests/test_pages_dom.py `test_scroll_drives_an_infinite_feed_until_it_ends`,
  //   `test_scroll_to_element_and_stale_refs_after_dom_change`.
  async function pageScroll(to, ref, waitMs, pin) {
    if (pin !== undefined && location.href !== pin) return {error:"DocumentChanged"}; // #14813
    let el = null;
    if (to === "element") {
      el = globalThis.__trustyBrowserRefs?.resolve?.(ref);
      if (!el) return {error:"StaleElement"};
    }
    const root = document.scrollingElement || document.documentElement, before = root.scrollHeight;
    let added = false, quiet = null, finish;
    const done = new Promise(resolve => { finish = resolve; });
    const observer = new MutationObserver(records => {
      if (!records.some(r => [...r.addedNodes].some(n => n !== globalThis.trustyOverlay?.host))) return; // #12983: not our marks.
      added = true;
      clearTimeout(quiet);
      quiet = setTimeout(finish, 150);
    });
    observer.observe(document, {childList:true, subtree:true});
    const limit = setTimeout(finish, waitMs);
    const step = Math.round(innerHeight * 0.9);
    if (to === "element") el.scrollIntoView({block:"center", inline:"center"});
    else if (to === "down") scrollBy(0, step);
    else if (to === "up") scrollBy(0, -step);
    else if (to === "top") scrollTo(0, 0);
    else scrollTo(0, root.scrollHeight);
    if (waitMs > 0) await done;
    observer.disconnect();
    clearTimeout(limit);
    clearTimeout(quiet);
    if (pin !== undefined && location.href !== pin) return {error:"PageMoved"}; // #14813
    const y = Math.round(scrollY), height = root.scrollHeight;
    return {ok:true, view:{scroll_y:y, scroll_height:height, viewport_height:innerHeight,
      grew:added && height > before, at_end:y + innerHeight >= height - 2}};
  }

  // Why: sites that need native input or user activation reject synthetic clicks (#11294).
  // What: drives Chrome DevTools Protocol input through `send(method, params)`, so every event the page
  //   sees is trusted. A click is move, press, release at the point. Typing stays on pageKeys.
  // Test: tests/test_pages_dom.py `test_trusted_click_arrives_trusted`.
  const trusted = {
    async click(send, {x, y}) {
      const at = {x, y, button:"left", clickCount:1};
      await send("Input.dispatchMouseEvent", {type:"mouseMoved", x, y});
      await send("Input.dispatchMouseEvent", {type:"mousePressed", ...at, buttons:1});
      await send("Input.dispatchMouseEvent", {type:"mouseReleased", ...at, buttons:0});
    },
    // A native dialog blocks the page until answered: an alert is acknowledged, any other follows `policy`.
    accepts:(type, policy) => type === "alert" || policy === "accept",
  };

  // Why: a file input cannot be typed into; the agent must hand the page real file bytes (#11289).
  // What: builds File objects from base64 data, sets them through a DataTransfer, then fires bubbling
  //   input and change as a user's pick would. A target that is not an enabled <input type=file>, or more
  //   than one file for a single-file input, answers NotEditable and changes nothing.
  // Test: tests/test_pages_dom.py `test_set_files_reaches_the_page_and_the_server`,
  //   `test_set_files_refuses_other_targets`.
  function pageSetFiles(ref, files, pin) {
    if (pin !== undefined && location.href !== pin) return {error:"DocumentChanged"}; // #14813
    const el = globalThis.__trustyBrowserRefs?.resolve?.(ref);
    if (!el) return {error:"StaleElement"};
    const isFile = el.localName === "input" && (el.getAttribute("type") || "").toLowerCase() === "file";
    if (!isFile || el.disabled || (files.length > 1 && !el.multiple)) return {error:"NotEditable"};
    const transfer = new DataTransfer();
    // PR #11305 delta review: bad base64 answers NotEditable, never a thrown error.
    try {
      for (const {name, type, data} of files) {
        const raw = atob(data), bytes = new Uint8Array(raw.length);
        for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
        transfer.items.add(new File([bytes], name, {type}));
      }
    } catch {
      return {error:"NotEditable"};
    }
    el.files = transfer.files;
    el.dispatchEvent(new Event("input", {bubbles:true, composed:true}));
    el.dispatchEvent(new Event("change", {bubbles:true}));
    return {ok:true};
  }
  // In-page entry points for tests and the live check; the worker injects pageKeys itself.
  const pageType = (ref, text) => pageKeys(ref, "type", text);
  const pagePress = (ref, key, modifiers) => pageKeys(ref, "press", {key, modifiers});

  // Why: a native <select> ignores synthetic clicks on its options and is not a typing target, so an agent
  //   had no way to choose a value (#11285).
  // What: resolves the ref; a target that is not a single-choice, enabled select answers NotSelectable. Picks
  //   the first enabled option whose value equals `value`, else whose label does; none answers NoSuchOption.
  //   An option already selected dispatches nothing. Otherwise sets selectedIndex and dispatches bubbling
  //   input and change. `changed` compares the value before and after, so a handler that reverts the choice
  //   reports changed:false; `value` is the select's value afterwards. #14496: a secret select (pageInspect's
  //   `secret`, kept beside `resolve`) answers `secret` instead of both, as pageKeys's native does.
  // Test: tests/test_pages_dom.py `test_select_sets_value_and_reports_no_effect`,
  //   `test_select_refuses_non_select_and_unknown_options`, `test_select_fixture_logs_the_change`;
  //   tests/js/protected_fields.test.mjs `page_select answers a protected select like a protected value field`.
  function pageSelect(ref, value, pin) {
    if (pin !== undefined && location.href !== pin) return {error:"DocumentChanged"}; // #14813
    const el = globalThis.__trustyBrowserRefs?.resolve?.(ref);
    if (!el) return {error:"StaleElement"};
    if (el.localName !== "select" || el.multiple || el.disabled || el.matches(":disabled")) return {error:"NotSelectable"};
    const options = [...el.options].filter(o => !o.disabled && !o.matches(":disabled"));
    const option = options.find(o => o.value === value) || options.find(o => o.label.trim() === value.trim());
    if (!option) return {error:"NoSuchOption"};
    const before = el.value;
    const report = changed => globalThis.__trustyBrowserRefs.secret?.(el) !== false ? {ok:true, secret:true}
      : {ok:true, changed, value:el.value};
    if (option.selected) return report(false);
    el.focus();
    if (pin !== undefined && location.href !== pin) return {error:"PageMoved"}; // #14813
    el.selectedIndex = option.index;
    el.dispatchEvent(new Event("input", {bubbles:true, composed:true}));
    el.dispatchEvent(new Event("change", {bubbles:true}));
    return report(el.value !== before);
  }

  // Why: menus and tooltips open on pointer entry, and an agent had no way to move the pointer (#11287).
  // What: resolves the ref, scrolls it into view and moves the synthetic pointer from the element this
  //   page last hovered to it, across shadow roots and same-origin frames: out/leave on the old path, over/enter
  //   on the new one (enter from the outermost ancestor down, leave from the innermost up), then
  //   pointermove/mousemove at the centre. Each event's `view` is the window of its own target's document.
  //   Hovering the same element again sends only the moves. The events are untrusted, so CSS `:hover` does
  //   not match; that needs trusted input (#11294).
  // Test: tests/test_pages_dom.py `test_hover_fires_enter_over_and_move_then_leaves_the_old_target`,
  //   `test_hover_fixture_reveals_the_hover_action`,
  //   `test_hover_reaches_an_element_inside_a_same_origin_iframe`.
  function pageHover(ref, pin) {
    if (pin !== undefined && location.href !== pin) return {error:"DocumentChanged"}; // #14813
    const el = globalThis.__trustyBrowserRefs?.resolve?.(ref);
    if (!el) return {error:"StaleElement"};
    el.scrollIntoView({block:"center", inline:"center"});
    const box = el.getBoundingClientRect();
    const at = {cancelable:true, composed:true, pointerType:"mouse", isPrimary:true,
      clientX:box.left + box.width / 2, clientY:box.top + box.height / 2};
    const KEY = "__trustyBrowserHover";
    let last = globalThis[KEY]?.deref();
    if (last && !last.isConnected) last = null;
    // #11300: the chain crosses shadow hosts and same-origin frame elements, so a move from the top page
    // into a frame leaves only what the pointer left and enters the frame element and the target.
    const parent = node => node.parentElement || node.parentNode?.host ||
      (node.parentNode === node.ownerDocument ? node.ownerDocument.defaultView?.frameElement : null);
    const path = node => { const out = []; for (; node; node = parent(node)) out.push(node); return out; };
    const fire = (target, kinds, bubbles, relatedTarget) => {
      const view = target.ownerDocument.defaultView;
      for (const [Kind, type] of kinds)
        target.dispatchEvent(new Kind(type, {...at, view, bubbles, relatedTarget}));
    };
    if (last !== el) {
      const old = last ? path(last) : [], now = path(el);
      if (last) {
        fire(last, [[PointerEvent, "pointerout"], [MouseEvent, "mouseout"]], true, el);
        for (const node of old.filter(n => !now.includes(n)))
          fire(node, [[PointerEvent, "pointerleave"], [MouseEvent, "mouseleave"]], false, el);
        if (pin !== undefined && location.href !== pin) return {error:"PageMoved"}; // #14813: a handler left the page.
      }
      fire(el, [[PointerEvent, "pointerover"], [MouseEvent, "mouseover"]], true, last);
      for (const node of now.filter(n => !old.includes(n)).reverse())
        fire(node, [[PointerEvent, "pointerenter"], [MouseEvent, "mouseenter"]], false, last);
      globalThis[KEY] = new WeakRef(el);
    }
    fire(el, [[PointerEvent, "pointermove"], [MouseEvent, "mousemove"]], true, null);
    return {ok:true};
  }

  // URL floor: https any host, or http on 127.0.0.1 or localhost; no credentials; at most 8192 characters.
  // #12619: localhost is loopback too; Connect grants it beside 127.0.0.1.
  // Test: tests/js/pages.test.mjs `a tab opens on loopback http on any port and on no other http host`.
  function urlAllowed(url) {
    if (typeof url !== "string" || !url || url.length > 8192) return false;
    let address;
    try { address = new URL(url); } catch { return false; }
    if (address.username || address.password) return false;
    return address.protocol === "https:" ||
      (address.protocol === "http:" && ["127.0.0.1", "localhost"].includes(address.hostname));
  }
  // #11286: the keys page_press accepts; any other single printable character is also a key.
  const NAMED_KEYS = ["Enter","Tab","Escape","Backspace","Delete","ArrowUp","ArrowDown","ArrowLeft","ArrowRight",
    "Home","End","PageUp","PageDown","Space"];
  const MODIFIERS = ["Shift","Control","Alt","Meta"];
  function keyAllowed(key) {
    if (typeof key !== "string") return false;
    if (NAMED_KEYS.includes(key) || key === " ") return true;
    return [...key].length === 1 && !/[\p{C}\p{Z}]/u.test(key);
  }
  const modifiersAllowed = value => Array.isArray(value) && value.every(m => MODIFIERS.includes(m)) &&
    new Set(value).size === value.length;
  const {pageInspect, pageRead, pageFind, pageFrames} = globalThis.TrustyPageRead;
  return {pageProbe, pageInspect, pageRead, pageFind, pageFrames, pageTarget, pageScriptClick, pageView, pageFocus,
    pageHover,
    pageKeys, pageType,
    pagePress,
    pageScroll, pageSelect, pageSetFiles, pageDrag, trusted, urlAllowed, keyAllowed, modifiersAllowed};
})();

// Why: the broker's page commands must be confined by the worker alone, whatever Chrome would allow.
// What: validates each command in the contract's check order (op, fields, email, grant, scope, tab),
//   then runs it against the explicit tab id. No path reads "the active tab".
// Test: tests/test_worker.mjs `a tab grant never reaches another tab`, `stale document refuses before the page runs`.
TrustyPages.commands = deps => {
  const {pageProbe, pageInspect, pageFrames, pageTarget, pageScriptClick, pageView, pageFocus, pageHover, pageKeys,
    pageScroll,
    pageSelect,
    pageSetFiles,
    pageDrag, trusted, urlAllowed,
    keyAllowed, modifiersAllowed} = TrustyPages;
  // #11352: a TextDropped refusal also says what was typed and what landed.
  // #11808: `frame` names the child a refused frame action had resolved.
  // #12244: `holder`, `cause` and `next` say who refused the debugger and what to do.
  // #12255: `reason`, `site` and `landed` say which check could not confirm an outcome, and where a click went.
  // #12438: `stage` says which step of a click was reached when it was refused or its outcome was lost.
  // #12446: `fallback` says why the script click could not run after a refused trusted click.
  const RELAYED = ["tab","origin","access","document","typed","accepted","entered","frame","holder","cause","next",
    "reason","site","landed","stage","fallback","exception", // #14034: `exception` names a worker_exception's class.
    "matches","before","after", // #14053: what page_replace_text found, and the blocks before and after damage.
    "captured_base64_chars","limit_base64_chars"]; // #12777: the size and limit of a CaptureTooLarge.
  const REASONS = ["revoked","tab_closed","browser_gone","unenrolled","audit","closed","expired"];
  const REF = /^[0-9]{1,9}\.[0-9]{1,6}$/;
  const tab = v => Number.isInteger(v) && v >= 0;
  const doc = v => v === null || (typeof v === "string" && v.length > 0 && v.length <= 8192);
  const ref = v => typeof v === "string" && REF.test(v);
  // #11301: a ref from a cross-origin child frame is "<frameKey>:<epoch>.<n>"; scope_ref and within_ref take it,
  //   and (#11808) so do the six actions below that take actRef or scopeRef as `ref`.
  const FRAME_REF = /^([0-9]{1,9}):([0-9]{1,9}\.[0-9]{1,6})$/;
  const scopeRef = v => v === null || ref(v) || (typeof v === "string" && FRAME_REF.test(v));
  // #11808: click, hover, type, press, select and scroll also act on a frame-scoped ref; drag and upload do not.
  const actRef = v => scopeRef(v) && v !== null;
  const bool = v => typeof v === "boolean";
  const term = v => v === null || (typeof v === "string" && v.length > 0 && v.length <= 200);
  const SCROLL_TO = ["down","up","top","bottom","element"];
  // #11289: at most 10 files and 700000 base64 characters, so a frame stays under the 1 MiB native limit.
  const B64 = /^[A-Za-z0-9+/]*={0,2}$/;
  const files = v => Array.isArray(v) && v.length >= 1 && v.length <= 10 &&
    v.reduce((sum, f) => sum + (typeof f?.data === "string" ? f.data.length : Infinity), 0) <= 700000 &&
    v.every(f => f && typeof f === "object" && Object.keys(f).length === 3 &&
      typeof f.name === "string" && f.name.length > 0 && f.name.length <= 255 && !/[\\/]/.test(f.name) &&
      typeof f.type === "string" && f.type.length <= 255 &&
      typeof f.data === "string" && f.data.length % 4 === 0 && B64.test(f.data));
  const dialog = v => v === "accept" || v === "dismiss";
  const coord = v => Number.isFinite(v) && v >= 0 && v <= 100000;
  const VIEW = ["css_width","css_height","device_pixel_ratio","zoom","scroll_x","scroll_y"];
  const view = v => v !== null && typeof v === "object" && !Array.isArray(v) && Object.keys(v).length === VIEW.length &&
    VIEW.every(k => Number.isFinite(v[k]));
  // #11211: base64 characters a capture may carry, so the reply stays under the 1 MiB native frame limit.
  const CAPTURE_BUDGET = 700000;
  // #12983: the tab group and marks (indicator.js); a harness that stubs the indicator has none.
  const marks = globalThis.TrustyControlIndicator ?? {};
  // #12983: tab ops that only look at the tab, or end it, do not mark it as worked in. #13486: page_timing draws
  //   nothing into the page it measures.
  //   A capture shows the banner, whose drawing sends no request, so the user can cancel it.
  const UNMARKED = ["page_tab","page_downloads","page_close_tab","page_timing","page_capture_fetch"];
  // #13580: the capture ops exist where netcapture.js is loaded (the worker always loads it).
  const netcap = globalThis.TrustyNetCapture;
  const consoles = globalThis.TrustyConsoleRead; // #11213: absent in some unit tests.
  const doms = globalThis.TrustyPageDom; // #14814: absent in some unit tests.
  const cancels = globalThis.TrustyCancel;
  // #12983: the Cancel watch (cancel.js `start`) of each command under way.
  const stops = new WeakMap();
  const stopOf = req => stops.get(req);
  // #12983: the grants that ended while this worker ran, from the moment grant_end came: the table loses the row later.
  const ends = new Set();
  // Why: a grant can end, or the native link be lost, while a command waits for its tab, its headers or its banner;
  //   what those stop finds nothing of the command yet.
  // What: `fallen` names what an ended grant or a lost link answers; `stands` throws it. `served` calls `stands` with
  //   no await before the op starts.
  // Test: tests/js/prepared_stop.test.mjs.
  const fallen = (req, live) => !live() ? "BrowserDisconnected" : ends.has(req.grant) ? "UnknownGrant" : null;
  const stands = (req, live) => {
    const error = fallen(req, live);
    if (error) throw refuse(error);
  };
  const headers = globalThis.TrustyHeaders; // #14102: absent in some unit tests.
  // #14053: one line of text; a control character in the replacement would press a key or split the block.
  const line = v => typeof v === "string" && v.length <= 8192 && !/\p{Cc}/u.test(v);
  const name = v => v === null || (typeof v === "string" && v.length > 0 && v.length <= 128); // #12983
  const SPECS = {
    link_check:{}, page_tabs:{}, page_tab:{tab}, page_click:{tab, document:doc, ref:actRef, dialog},
    page_drag:{tab, document:doc, ref, target:ref},
    // #11356: the broker always sends every read control.
    page_read:{tab, document:doc, scope_ref:scopeRef, viewport_only:bool, include_text:bool, attributes:bool,
      max_chars:v => Number.isInteger(v) && v >= 1000 && v <= 250000},
    // #11357: at least one of role, name and text; within_ref limits the search to a subtree.
    page_find:{tab, document:doc, role:term, name:term, text:term, within_ref:scopeRef, attributes:bool,
      limit:v => Number.isInteger(v) && v >= 1 && v <= 50},
    page_hover:{tab, document:doc, ref:actRef},
    page_type:{tab, document:doc, ref:actRef, text:v => typeof v === "string" && v.length <= 8192},
    // #14053: `occurrence` null needs a single match; "" as `replace` deletes the range.
    page_replace_text:{tab, document:doc, ref:actRef, replace:line,
      find:v => typeof v === "string" && v.length > 0 && v.length <= 8192,
      occurrence:v => v === null || (Number.isInteger(v) && v >= 1 && v <= 10000)},
    // #11291: `ref` is a string exactly when `to` is "element"; `wait_ms` bounds the wait for new content.
    page_scroll:{tab, document:doc, to:v => SCROLL_TO.includes(v), ref:scopeRef,
      wait_ms:v => Number.isInteger(v) && v >= 0 && v <= 5000},
    // #11286: `ref` null presses the key on the focused element.
    page_press:{tab, document:doc, ref:scopeRef, key:keyAllowed, modifiers:modifiersAllowed},
    page_select:{tab, document:doc, ref:actRef, value:v => typeof v === "string" && v.length <= 8192},
    page_navigate:{tab, url:v => typeof v === "string" && v.length > 0 && v.length <= 8192},
    page_upload:{tab, document:doc, ref, files}, page_downloads:{tab},
    page_back:{tab}, page_forward:{tab}, page_reload:{tab},
    page_switch:{tab},
    page_emulate:{tab, ...TrustyEmulation.spec},
    // #11208: tab lifecycle; #11211: screenshots and coordinate input (viewport CSS pixels from the broker).
    page_open_tab:{url:v => typeof v === "string" && v.length > 0 && v.length <= 8192},
    page_close_tab:{tab},
    // #11211: viewport only; element capture is a non-goal.
    page_screenshot:{tab, document:doc}, page_timing:{tab, document:doc, ...TrustyTiming.spec}, // #13486: data only.
    page_click_at:{tab, document:doc, x:coord, y:coord, metrics:view, dialog},
    page_type_at:{tab, document:doc, x:coord, y:coord, metrics:view, dialog,
      text:v => typeof v === "string" && v.length <= 8192},
    // #12983: whose work the tab's banner names; `on` false: its lease ended.
    tab_mark:{tab, client:name, project:name, on:bool},
    grant_end:{reason:v => REASONS.includes(v), last:v => typeof v === "boolean"},
    ...(netcap ? {page_capture_network:{tab, document:doc, ...netcap.spec}, page_capture_fetch:{tab, ...netcap.fetchSpec}}
      : {}), // #13580: settings as data only.
    // #11213: settings as data only; the stop is the broker's, when the reading agent has gone.
    ...(consoles ? {page_console_read:{tab, document:doc, ...consoles.spec}, page_console_stop:{tab}} : {}),
    ...(headers ? {page_headers:{tab, ...headers.spec}} : {}), // #14102
    ...(doms ? {page_dom:{tab, document:doc, ...doms.spec}, page_dom_stop:{tab}} : {}), // #14814, #14815
  };
  const refuse = (error, fields = {}) => Object.assign(new Error(error), {fields});
  // #12255: an OutcomeUnknown names a distinct `reason` and the `site` that raised it.
  const unknown = (reason, site, fields = {}) => refuse("OutcomeUnknown", {reason, site, ...fields});
  // #12438: names the click step a refusal or lost outcome left at, unless it already names one.
  const staged = (error, stage) => {
    if (error?.fields && error.fields.stage === undefined) error.fields.stage = stage;
    return error;
  };
  const none = {access:false, document:null, origin:null, title:null};

  // `withUrl` adds the top document's url (#11301); page_tab's PROBE result carries none.
  async function probe(tabId, withUrl = false) {
    let hit;
    try {
      [hit] = await chrome.scripting.executeScript({target:{tabId, frameIds:[0]}, func:pageProbe});
    } catch { return none; }
    if (!Array.isArray(hit?.result) || typeof hit.documentId !== "string" || typeof hit.result[0] !== "string") return none;
    await deps.remember(tabId, hit.result[0]);
    const seen = {access:true, document:hit.documentId, origin:hit.result[0], title:String(hit.result[1]).slice(0, 200)};
    return withUrl ? {...seen, url:String(hit.result[2] ?? "").slice(0, 2048)} : seen;
  }
  // #12639: grants are profile-wide, so a tab without access needs the extension reload that installs the
  //   manifest's hosts, then Connect; the broker's refusal.rs `ACCESS_NEXT` carries the same text.
  // Test: tests/js/pages.test.mjs `a tab without access is refused with the reload and Connect remedy`.
  const ACCESS_NEXT = "Reload the Trusty Browser extension in chrome://extensions, then click Connect in its popup";
  async function needed(tabId) {
    return refuse("PermissionNeeded", {tab:tabId, origin:await deps.originOf(tabId), next:ACCESS_NEXT});
  }

  // #11301: cross-origin child frames for page_read and page_find (docs/activation-codes.md, "Element addressing").
  const CHILD_FRAMES = 8, DENIED_FRAMES = 20, READ_LIMIT = 262144 - 512;
  // "<tab>:<frameKey>" -> {document, origin, url} of the child document a read reported, so a frame-scoped ref
  // names that document only.
  const frameDocs = new Map();
  // True only when Chrome holds host permission for `origin` itself; activeTab and a parent's grant do not count.
  async function granted(origin) {
    let url;
    try { url = new URL(origin); } catch { return false; }
    if (url.protocol !== "https:" && url.protocol !== "http:") return false;
    try {
      return await chrome.permissions.contains({origins:[url.protocol + "//" + url.hostname + "/*"]}) === true;
    } catch { return false; }
  }
  // Why: a child frame's content may reach the agent only under host permission for that child's own origin
  //   (#11301); the worker holds no webNavigation permission, so it finds frames by injecting.
  // What: injects pageFrames into every frame. Each root child frame (its parent may not enter it) is checked on
  //   its own origin: an opaque origin, a missing permission or more than CHILD_FRAMES granted frames deny it.
  //   #14814: a `src` only says where a frame began. Its site is denied while a frame with that `src` may have given no
  //   answer: as "no_permission" when it is not granted, else as "navigated". A read with `text` counts the latter in
  //   `unread` instead. `closed` holds the sites of which a frame surely stays unread: no answer came from its place,
  //   or its own document is refused. An opaque document is no site.
  //   Answers null when the top frame did not answer, else {top, frames, denied, closed, unread}; it reads no child content.
  //   #14812: with `text`, each frame has a `state` (TrustyFrameActs.textGaps). #14810: `unread` counts the shown
  //   frames that are neither in `frames` nor denied, such as one that failed to load.
  // Test: tests/extension/test_frames.mjs `a granted child frame is read with attribution`,
  //   `a child frame without host permission is denied with no content`, `grants are not inherited by grandchildren`;
  //   tests/js/frame_kinds.test.mjs `page_dom names exactly what it does not send`.
  async function framesOf(tabId, text = false) {
    let hits;
    try { hits = await chrome.scripting.executeScript({target:{tabId, allFrames:true}, func:pageFrames}); } catch { return null; }
    const top = Array.isArray(hits) ? hits.find(h => h?.frameId === 0) : null;
    if (typeof top?.documentId !== "string" || typeof top.result?.origin !== "string") return null;
    const frames = [], denied = new Map(), closed = new Set();
    const deny = (origin, reason) => { if (denied.size < DENIED_FRAMES && !denied.has(origin)) denied.set(origin, reason); };
    const listed = h => Array.isArray(h.result.children) ? h.result.children.filter(o => typeof o === "string") : [];
    const read = [top];
    const roots = hits.filter(h => Number.isInteger(h?.frameId) && h.frameId !== 0 && h.result?.root === true &&
      typeof h.documentId === "string" && typeof h.result.origin === "string").sort((a, b) => a.frameId - b.frameId);
    for (const h of roots) {
      const origin = h.result.origin;
      if (!/^https?:\/\//.test(origin)) { deny(origin, "opaque"); continue; }
      const reason = !await granted(origin) ? "no_permission" : frames.length === CHILD_FRAMES ? "frame_limit" : null;
      if (reason) { deny(origin, reason); closed.add(origin); continue; }
      frames.push({id:h.frameId, origin, url:String(h.result.url ?? "").slice(0, 2048), document:h.documentId});
      read.push(h);
    }
    // #14814: the answers and the frame elements at each place. Frames in the shadow trees of one document share "?".
    const landed = new Map(), held = new Map(), count = (map, place) => map.set(place, (map.get(place) ?? 0) + 1);
    for (const h of hits) {
      if (typeof h?.result?.place === "string") count(landed, h.result.place);
      for (const f of h?.result?.frames ?? []) count(held, f.place);
    }
    const above = place => place.split("/").slice(0, -1).join("/");
    // Below "?" an answer can come from a frame of another document.
    const answered = ({place}) => !above(place).includes("?") && (landed.get(place) ?? 0) >= held.get(place);
    // False when a frame that runs scripts gave no place, or stands where its page had none: the places moved meanwhile.
    const settled = hits.every(h => h === top || (typeof h?.result?.place === "string" &&
      (h.result.place.includes("?") || held.has(h.result.place) || !landed.has(above(h.result.place)))));
    const strayed = new Set();
    for (const origin of new Set(read.flatMap(listed))) {
      const named = read.flatMap(h => h.result.frames ?? []).filter(f => f.unread && f.origin === origin);
      if (named.length && named.every(answered)) continue;
      if (await granted(origin)) { if (named.length) strayed.add(origin); continue; }
      deny(origin, "no_permission");
      if (settled && named.some(f => !landed.has(f.place))) closed.add(origin);
    }
    const gaps = TrustyFrameActs.textGaps(hits, read, denied);
    for (const frame of text ? frames : []) frame.state = gaps.state(frame.id);
    for (const origin of text ? [] : strayed) deny(origin, "navigated");
    return {top, frames, closed, unread:gaps.unread,
      denied:[...denied].map(([origin, reason]) => ({origin, reason}))};
  }
  const frameKey = (tab, id) => tab + ":" + id;
  // #14813: the checks of a command fixed to an attached page; `pinArg` is the last argument of the injected functions.
  const pins = TrustyPin.worker({refuse, unknown, granted, accessNext:ACCESS_NEXT, stop:req => {
    if (req.op === "page_timing") return TrustyTiming.cancel(req.tab);
    if (req.op === "page_dom") return doms.cancelTab(req.tab); // #14814
    if (req.op === "page_console_read") return consoles.cancelRead(req.grant, req.tab);
    return req.op.startsWith("page_capture_") ? netcap.cancelTab(req.tab) : null;
  }});
  const pinArg = req => req.pin ? [req.pin.url] : [];
  const topOf = req => req.pin ? {tabId:req.tab, documentIds:[req.pin.document]} : {tabId:req.tab, frameIds:[0]};
  // #11808: resolves a frame-scoped action ref to the child document a read recorded.
  const frameActs = TrustyFrameActs.worker({refuse, probe, granted, frameDocs, frameKey, pageProbe,
    accessNext:ACCESS_NEXT});
  // A child entry's ref (and its container's) gain the frame key; every entry names its frame.
  const inFrame = (id, entry) => id === 0 ? {...entry, frame:0} : {...entry, ref:id + ":" + entry.ref, frame:id,
    ...(entry.in ? {in:{...entry.in, ref:id + ":" + entry.in.ref}} : {})};
  const {tally} = TrustyFrameActs; // #14810
  const withheld = frame => [{kind:frame?.state === "hidden" ? "hidden_frame" : "unplaced_frame", count:1}];
  // #14812: the random start of every marker line of one read. It goes to the isolated worlds only, so page text
  // cannot carry it, and the reply names it as `text_marker`.
  const newMark = () => [...crypto.getRandomValues(new Uint8Array(5))].map(b => b.toString(16).padStart(2, "0")).join("");
  const marked = options => options.include_text ? {text_marker:options.mark} : {};
  const size = value => new TextEncoder().encode(JSON.stringify(value)).length;
  // Cuts text first, then entries from the end (child frames come last), until `out` fits `budget`.
  function fit(out, list, budget) {
    for (let over = size(out) - budget; over > 0; over = size(out) - budget) {
      out.truncated = true;
      if (out.text) out.text = TrustyFrameActs.longest(out.text, text => size({...out, text}) <= budget); // #14810
      else if (out[list].length) out[list].pop();
      else break;
    }
    return out;
  }
  // Runs pageInspect in one child document only; null when it navigated or answered another origin.
  async function childInspect(tabId, frame, mode, options) {
    let hit;
    try {
      [hit] = await chrome.scripting.executeScript({target:{tabId, documentIds:[frame.document]}, func:pageInspect,
        args:[mode, 512, {...options, frame:true}]});
    } catch { return null; }
    const result = hit?.result;
    if (!result || result.error || hit.documentId !== frame.document || result.origin !== frame.origin) return null;
    return result;
  }
  // Why: one result must say which frame each entry came from and which frames were withheld (#11301).
  // What: adds `frames` ({id, origin, url, document}, the top first as id 0) and `denied_frames`, reads each
  //   granted child with its share of the budget, appends its entries with frame-scoped refs, records
  //   frameKey -> documentId for later scoped reads, then bounds the list to `limit` and the bytes to `budget`.
  // Test: tests/extension/test_frames.mjs `a granted child frame is read with attribution`,
  //   `the frame count and byte share stay inside the result budget`,
  //   `include_text reads each granted child frame's text within its share`.
  async function withFrames(req, base, plan, mode, options, limit, budget) {
    const list = mode === "read" ? "elements" : "matches";
    for (const key of [...frameDocs.keys()]) if (key.startsWith(req.tab + ":")) frameDocs.delete(key);
    const url = base.url ?? String(plan.top.result.url ?? "").slice(0, 2048);
    const out = {...base, [list]:base[list].map(e => inFrame(0, e))};
    const frames = [{id:0, origin:base.origin, url, document:base.document}], denied = [...plan.denied];
    const omitted = [base.text_omitted];
    for (const {state, ...frame} of plan.frames) {
      // #14810: a child cannot tell that the page hides its frame, so its text is asked for only when it is shown.
      const mute = mode === "read" && options.include_text && state !== "shown";
      const child = await childInspect(req.tab, frame, mode, mute ? {...options, include_text:false} : options);
      if (!Array.isArray(child?.[list])) {
        if (!denied.some(d => d.origin === frame.origin)) denied.push({origin:frame.origin, reason:"navigated"});
        continue;
      }
      frames.push(frame);
      frameDocs.set(frameKey(req.tab, frame.id), {document:frame.document, origin:frame.origin, url:frame.url,
        top:base.document});
      out[list].push(...child[list].map(e => inFrame(frame.id, e)));
      // #11284: a child's text joins the result's text under a frame marker; it was read within its share.
      if (mode === "read" && child.text) out.text += "\n\n" + options.mark + " [frame " + frame.id + "]\n" + child.text;
      if (child.truncated) out.truncated = true;
      omitted.push(mute ? withheld({state}) : child.text_omitted);
    }
    // #14810: the plan knows which shown frames were read or denied; the in-page counts do not.
    delete out.text_omitted;
    if (mode === "read" && options.include_text) Object.assign(out, tally(omitted, plan.unread));
    if (out[list].length > limit) { out[list].length = limit; out.truncated = true; }
    return fit({...out, frames, denied_frames:denied.slice(0, DENIED_FRAMES)}, list, budget);
  }
  // Why: a frame-scoped ref must name the child document it was read from, never one the frame navigated to.
  // What: looks up the frame key a read recorded (StaleElement when unknown), re-checks the child origin's
  //   permission, and injects only into that documentId: a navigated frame's document is gone, so Chrome
  //   refuses and the ref answers StaleElement.
  // Test: tests/extension/test_frames.mjs `a child ref is refused once its frame navigated`.
  async function frameScoped(req, mode, key, options) {
    const [, id, local] = FRAME_REF.exec(req[key]);
    const known = frameDocs.get(frameKey(req.tab, id));
    if (!known) throw refuse("StaleElement", {tab:req.tab});
    const top = await probe(req.tab, true);
    if (!top.access || !await granted(known.origin)) throw await needed(req.tab);
    const frame = {id:Number(id), document:known.document, origin:known.origin, url:known.url};
    // #14810: the frame may be hidden since the read that gave the ref. #14812: a lookup that fails withholds the text.
    const now = options.include_text ?
      (await framesOf(req.tab, true))?.frames.find(f => f.id === frame.id && f.document === frame.document) : null;
    const mute = options.include_text === true && now?.state !== "shown";
    const result = await childInspect(req.tab, frame, mode, {...options, [key]:local, ...(mute ? {include_text:false} : {})});
    const list = mode === "read" ? "elements" : "matches";
    if (!Array.isArray(result?.[list])) {
      frameDocs.delete(frameKey(req.tab, id));
      throw refuse("StaleElement", {tab:req.tab});
    }
    const head = {document:top.document, origin:top.origin};
    const out = mode === "read" ? {...head, url:top.url, title:top.title, text:result.text, elements:[],
      truncated:result.truncated, ...tally([mute ? withheld(now) : result.text_omitted]), ...marked(options)} : {...head, matches:[], truncated:result.truncated === true};
    out[list] = result[list].map(e => inFrame(frame.id, e));
    const frames = [{id:0, origin:top.origin, url:top.url, document:top.document},
      {id:frame.id, origin:known.origin, url:known.url, document:known.document}];
    return fit({...out, frames, denied_frames:[]}, list, mode === "read" ? Math.min(READ_LIMIT, req.max_chars) : READ_LIMIT);
  }

  // Resolves true at the tab's next "complete" (after a "loading" unless `loading` is already true),
  // false after `ms` or on cancel.
  function settle(tabId, ms = 5000, loading = false) {
    let finish;
    const done = new Promise(resolve => {
      const listener = (id, info) => {
        if (id !== tabId) return;
        if (info.status === "loading") loading = true;
        if (loading && info.status === "complete") finish(true);
      };
      const timer = setTimeout(() => finish(false), ms);
      finish = value => { clearTimeout(timer); chrome.tabs.onUpdated.removeListener(listener); resolve(value); };
      chrome.tabs.onUpdated.addListener(listener);
    });
    return {done, cancel:() => finish(false)};
  }

  // Why: before a navigation commits, executeScript still runs in the old document, so a read would
  //   return it as current (#11354).
  // What: while the tab's status is "loading", waits up to 3 s for "complete"; still loading answers
  //   NavigationPending. Listens before re-checking the status, so a completion between the two is not lost.
  // Test: tests/test_worker.mjs `read during an unsettled navigation never returns the old document`.
  async function landed(tabId) {
    const loading = async () => {
      try { return (await chrome.tabs.get(tabId)).status === "loading"; } catch { throw refuse("TabNotFound", {tab:tabId}); }
    };
    if (!await loading()) return;
    const wait = settle(tabId, 3000, true);
    if (!await loading()) { wait.cancel(); return; }
    if (!await wait.done) throw refuse("NavigationPending", {tab:tabId});
  }

  async function arrived(tabId, wait) {
    const settled = await wait.done;
    const {access, document, origin} = await probe(tabId);
    return {access, document, origin, settled};
  }

  // Why: a cancelled navigation must not go on loading (#12983).
  // What: at the user's Cancel, ends `wait` and stops the load: window.stop() in the current document, then, while
  //   the tab still loads (a navigation that has not committed belongs to no document yet), CDP Page.stopLoading.
  //   Best effort; the command's answer has left before.
  // Test: tests/js/cancel.test.mjs `a cancelled navigation stops loading`.
  function pageStop() { window.stop(); }
  const halts = (req, wait) => stopOf(req).hook(async () => {
    wait.cancel();
    const brief = work => Promise.race([work.catch(() => {}), new Promise(done => setTimeout(done, 500))]);
    await brief(chrome.scripting.executeScript({target:{tabId:req.tab, frameIds:[0]}, func:pageStop}));
    if ((await chrome.tabs.get(req.tab)).status !== "loading") return;
    const turn = await TrustyEmulation.claim(req.tab);
    try { await brief(chrome.debugger.sendCommand({tabId:req.tab}, "Page.stopLoading", {})); } finally {
      await turn.release(turn.own);
    }
  });

  // Why: history and reload act on the explicit tab through chrome.tabs, so they need no page access and
  //   no extension reload path (#11292). What: goBack/goForward reject when the tab has no such history
  //   entry, which answers NoHistory with nothing changed; reload keeps the cache.
  // Test: tests/test_worker.mjs `back, forward and reload report where the tab landed`.
  async function step(req, method) {
    const tabId = req.tab, wait = settle(tabId);
    halts(req, wait);
    try {
      await (method === "reload" ? chrome.tabs.reload(tabId, {bypassCache:false}) : chrome.tabs[method](tabId));
    } catch {
      wait.cancel();
      try { await chrome.tabs.get(tabId); } catch { throw refuse("TabNotFound", {tab:tabId}); }
      // #12255: each OutcomeUnknown names its reason and site.
      throw method === "reload" ? unknown("reload_failed", "history.reload", {tab:tabId})
        : refuse("NoHistory", {tab:tabId});
    }
    return arrived(tabId, wait);
  }

  // #14340: the causes of an InvalidValue refusal (pageKeys native).
  const VALUE_CAUSES = ["malformed","below_min","above_max","step_mismatch"];
  // #14053: the `next` of a TextDamaged refusal.
  const DAMAGE_NEXT = "The page keeps the content in `after`; nothing was undone. Compare it with `before` and " +
    "repair it, or ask the user to; the same call would edit it again";
  // Why: hover/type/press/scroll/select/upload/drag run only inside the lease's document, or inside the
  //   child document a frame-scoped ref names (#11808), and never report work they did not do.
  // What: `args(ref)` builds the injected arguments from the ref to resolve: the request's own, or the
  //   child-local part of a frame ref, which runs in that child's documentId only (never the top). A reply
  //   from a frame adds `frame: {id, origin}`.
  // Test: tests/extension/test_frames.mjs `a granted child frame is typed into, submitted and read back`,
  //   `an action on a child origin without permission is refused and never reaches the top`.
  async function inject(req, func, args) {
    if (req.document === null) {
      const now = await probe(req.tab);
      throw refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    }
    const frame = await frameActs.of(req);
    try { return await injected(req, func, args, frame); } catch (error) { throw frameActs.tag(error, frame); }
  }
  async function injected(req, func, args, frame) {
    const target = frame ? frame.document : req.document;
    let hit;
    stopOf(req).check(); // #12983: a script that was sent cannot be stopped, so none is sent after a Cancel.
    try {
      [hit] = await chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[target]}, func,
        args:[...args(frame ? frame.childRef : req.ref), ...pinArg(req)]});
    } catch {
      if (frame) throw await frameActs.lost(req, frame);
      const now = await probe(req.tab);
      // The lease's document is still current, so the failure came from the page: the outcome is unknown.
      if (now.access && now.document === req.document) throw unknown("injection_failed", "inject");
      throw refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    }
    const result = hit?.result, error = result?.error;
    if (error === "DocumentChanged") throw pins.changed(req); // #14813
    if (error === "PageMoved") throw unknown("page_moved", "inject");
    if (["StaleElement","NotEditable","NotSelectable","NoSuchOption","NotDraggable"].includes(error)) {
      throw refuse(error, {tab:req.tab});
    }
    // #14053: nothing was changed, or the editor changed something else; `cause`, `before` and `after` say what.
    if (["TextNotFound","AmbiguousText","LinkInRange","EmbeddedContent","TextDamaged"].includes(error)) {
      throw refuse(error, {tab:req.tab, matches:result.matches, ...(error === "TextDamaged" ? {cause:result.cause,
        next:DAMAGE_NEXT, before:result.before, after:result.after} : {})});
    }
    if (error === "EditorReplaced") throw unknown("editor_replaced", "inject.text");
    // #14340: a value field refused the value; anything but one of the four cause tokens is not a known refusal.
    if (error === "InvalidValue") {
      if (!VALUE_CAUSES.includes(result.cause)) throw unknown("cause_unknown", "inject.value");
      throw refuse(error, {tab:req.tab, cause:result.cause});
    }
    // #14340: the field left the page before its value could be read back.
    if (error === "ValueUnconfirmed") throw unknown("value_unconfirmed", "inject.value");
    // #12246: focus on a frame owner no key can reach; nothing was typed. #12437: no `origin` any more.
    if (error === "NotTypable") throw refuse(error, {tab:req.tab});
    const counts = Number.isInteger(result?.typed) && Number.isInteger(result?.accepted);
    if (error === "TextDropped" && counts && typeof result.entered === "string") {
      throw refuse(error, {tab:req.tab, typed:result.typed, accepted:result.accepted,
        entered:result.entered.slice(0, 8192)});
    }
    if (result?.ok !== true || hit.documentId !== target) throw unknown("reply_unconfirmed", "inject.reply");
    const where = frame ? {frame:{id:frame.id, origin:frame.origin}} : {};
    // #14340: a value field reports what it holds after the page handled the events; a secret one, null.
    if (func === pageKeys && result.native === true) {
      if (result.secret === true) return {document:req.document, value:null, ...where};
      if (typeof result.value !== "string") throw unknown("value_unreported", "inject.value");
      return {document:req.document, value:result.value.slice(0, 8192), ...where};
    }
    // #11352: maxlength cut the typed text; the typing still succeeded.
    if (func === pageKeys && result.truncated === true) {
      if (!counts) throw unknown("truncation_uncounted", "inject.keys");
      return {document:req.document, truncated:true, typed:result.typed, accepted:result.accepted, ...where};
    }
    if (func === pageDrag) {
      if (typeof result.dropped !== "boolean") throw unknown("drop_unreported", "inject.drag");
      return {document:req.document, dropped:result.dropped};
    }
    if (func !== pageSelect) return {document:req.document, ...(result.view || {}), ...where};
    if (result.secret === true) return {document:req.document, value:null, ...where}; // #14496
    // #11285: a select reply must say whether the value moved; anything else cannot show what ran.
    if (typeof result.changed !== "boolean" || typeof result.value !== "string") {
      throw unknown("select_unreported", "inject.select");
    }
    return {document:req.document, changed:result.changed, value:result.value.slice(0, 8192), ...where};
  }

  // Why: Input.insertText goes to whatever the click focused, which must be the element the click hit (#12246).
  // What: injects pageFocus, with the click point, into the lease's top document after the click and after the
  //   insertText's own dialog and document checks. Focus on a frame owner it cannot read, focus that does not
  //   hold the click point, a malformed answer or a failed injection refuses NotTypable. A secret field types
  //   like any other (#12437). Nothing is typed before this returns.
  // Test: tests/js/pages.test.mjs `page_type_at refuses when the focus does not hold the click point`,
  //   `page_type_at refuses when the focus check injection fails`,
  //   `page_type_at refuses when the focus check answers for another document`,
  //   `the focus check is the last step before Input.insertText`.
  async function typable(req, point) {
    let hit;
    try {
      // #12246: the point lets pageFocus refuse a focus that lags or left the clicked element.
      [hit] = await chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[req.document]},
        func:pageFocus, args:[{x:point.x, y:point.y}, ...(req.pin ? [req.text, req.pin.url] : [])]});
    } catch { throw refuse("NotTypable", {tab:req.tab}); }
    if (hit?.result?.error === "DocumentChanged") throw pins.changed(req); // #14813
    if (hit?.result?.ok === true && hit.documentId === req.document) return;
    throw refuse("NotTypable", {tab:req.tab});
  }

  // #12244: the tab's debugger turn (TrustyEmulation.claim); a refused attach on a moved document is
  //   DocumentChanged, on the lease's document the named DebuggerBusy.
  async function claimed(req) {
    try { return await TrustyEmulation.claim(req.tab); } catch (error) {
      const now = await probe(req.tab);
      if (now.access && now.document === req.document) throw error?.fields ? error : refuse("DebuggerBusy", {tab:req.tab});
      throw refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    }
  }

  // Why: a click must arrive trusted, yet run only inside the lease's document and never report work it
  //   did not do (#11294).
  // What: probes first and attaches chrome.debugger only to an accessible tab still on the lease's document
  //   (before targeting, since Chrome's debugging bar resizes the viewport), injects pageTarget into that
  //   document only, then drives CDP input at the point it returns. Before every input event it re-probes
  //   and refuses DocumentChanged if the document or origin moved. Any
  //   native dialog is answered by `req.dialog` (an alert is always acknowledged); an answer Chrome
  //   rejects, or a command outlasting its time bound, answers OutcomeUnknown. It waits 100 ms in the page
  //   for a late dialog, then always detaches; after that its leftover work sends no CDP command. The
  //   reply names the last dialog seen. #12438: a refusal or OutcomeUnknown from the attach on names the
  //   `stage` reached (attach, page_enable, target, frame_locate, frame_watch, input_check, then dispatch,
  //   settle, witness once input was sent). (#12255) Each OutcomeUnknown names its `reason` and `site`; a click a
  //   child frame did not see adds `landed`, where the top document saw it ("owner", "top", "none", "unknown").
  // Test: tests/test_worker.mjs `click drives trusted input and answers dialogs`,
  //   `stale document refuses before the page runs`, `trusted input rechecks the document before every event`,
  //   `a no-access tab is never debugger-attached`, `a failed dialog answer or a hung command answers OutcomeUnknown`,
  //   `a timed-out click sends no input after a later attach`; tests/extension/test_emulation.mjs
  //   `a click that stalls before any input names the stage it reached`,
  //   `a click that stalls in a mouse event is OutcomeUnknown at stage dispatch`;
  //   tests/extension/test_background_click.mjs `a trusted click lands on a link and a button in a background tab`.
  // #12660: in a hidden tab, focus emulation is on for the attachment (stage page_enable), so input is acked.
  // #11211: `aim` replaces the ref lookup with another source of the point (a captured coordinate).
  // #12446: `clicks` (page_click, page_click_at) names the path in the reply, `path` "trusted", and lets a
  //   `scriptable` refusal of the trusted click fall back to `scripted`; the trusted click always runs first.
  async function act(req, drive, aim, clicks = false) {
    const changed = now => refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    if (req.document === null) throw changed(await probe(req.tab));
    const first = await probe(req.tab);
    if (!first.access || first.document !== req.document) throw changed(first);
    // #11808: a frame-scoped ref is resolved, and its origin's permission checked, before any attachment.
    const frame = await frameActs.of(req);
    try {
      const done = await attached(req, drive, aim, first, frame);
      return clicks ? {...done, path:"trusted"} : done;
    } catch (error) {
      if (!clicks || !scriptable(error)) throw frameActs.tag(error, frame);
      try { return await scripted(req, aim, frame, error); } catch (late) { throw frameActs.tag(late, frame); }
    }
  }
  async function attached(req, drive, aim, first, frame) {
    const changed = now => refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    // #11294: once act returns, its leftover work must not reach a later attachment to this tab.
    let aborted = false;
    const stop = stopOf(req); // #12983: nor may anything be sent once the user pressed Cancel.
    // #12438: the step reached, named on a refusal or a lost outcome. From `dispatch` on, input was sent.
    let stage = "attach", pressed = false;
    const debuggee = {tabId:req.tab}, raw = async (method, params = {}) => {
      if (aborted) throw unknown("after_return", "act.raw");
      stop.check();
      if (method.startsWith("Input.")) stage = "dispatch";
      return chrome.debugger.sendCommand(debuggee, method, params);
    };
    // Every input event runs only while the lease's document and origin are still the tab's top document.
    const send = async (method, params = {}, gate = null) => {
      if (method.startsWith("Input.")) {
        if (stage !== "dispatch") stage = "input_check";
        // An open dialog blocks the page probe, so its answer settles first.
        if (!(await answered)) throw unknown("dialog_unanswered", "act.send");
        const now = await probe(req.tab);
        if (!now.access || now.document !== req.document || now.origin !== first.origin) throw changed(now);
        if (req.pin) await pins.held(req); // #14813: the address too.
      }
      // #12246: `gate` (page_type_at's focus check) runs last, so no other round trip sits before the command.
      if (gate) await gate();
      if (params.type === "mousePressed") pressed = true;
      return raw(method, params);
    };
    // #11371: an emulated tab keeps its attachment; act() shares it and leaves it attached.
    // #12244: a refused attach names its holder and a next step; our own leftover is freed and retried.
    stop.check();
    const {own, release} = await claimed(req).catch(error => { throw staged(error, stage); });
    stage = "page_enable";
    // #12660: set once focus emulation is on; a shared (emulation) attachment has it turned off again.
    let focusing = false;
    let seen = null, answered = Promise.resolve(true), timer;
    const answer = (source, method, params) => {
      if (source.tabId !== req.tab || method !== "Page.javascriptDialogOpening") return;
      const accept = trusted.accepts(params?.type, req.dialog);
      seen = {type:String(params?.type), message:String(params?.message ?? "").slice(0, 1024), accepted:accept};
      answered = raw("Page.handleJavaScriptDialog", {accept}).then(() => true, () => false);
    };
    chrome.debugger.onEvent.addListener(answer);
    const bound = new Promise((_, reject) => {
      timer = setTimeout(() => reject(unknown("timed_out", "act.bound")), 5000);
    });
    try {
      await Promise.race([bound, stop.over, steps()]);
    } catch (error) {
      // An error Chrome threw carries no fields: name it as failure() and frameActs.tag would, plus the stage.
      const named = frame ? unknown("frame_exception", "frames.tag") : unknown("exception", "failure");
      throw staged(error?.fields ? error : named, stage);
    } finally {
      aborted = true;
      clearTimeout(timer);
      chrome.debugger.onEvent.removeListener(answer);
      // #12660: our own detach drops the override; a held emulation attachment stays, so it is undone here.
      if (focusing && !own) {
        await chrome.debugger.sendCommand(debuggee, "Emulation.setFocusEmulationEnabled", {enabled:false})
          .catch(() => {});
      }
      await release(own);
    }
    const where = frame ? {frame:{id:frame.id, origin:frame.origin}} : {};
    return seen ? {document:req.document, dialog:seen, ...where} : {document:req.document, ...where};

    async function steps() {
      await raw("Page.enable");
      // #12660: a hidden tab (an agent-opened background tab) draws no frames, and Chromium acks each CDP mouse
      //   event only at a frame, so a click there outran the 5 s bound at stage dispatch. Focus emulation lets
      //   the page draw while attached, without activating the tab or focusing its window.
      if (await hidden(req.tab)) {
        focusing = true;
        await raw("Emulation.setFocusEmulationEnabled", {enabled:true});
      }
      stage = "target";
      const point = await (aim || (() => targetOf(req, frame)))(own); // #14448: `own` tells atPoint the attach is ours.
      // #11808: a child's point is in its own viewport; CDP maps it through the owner iframe's quad, and the
      //   child must then confirm a trusted pointer event reached the target.
      if (frame) stage = "frame_locate";
      // #12983: locate's DOM.getNodeForLocation hit-tests pointer-events:none elements too, so the marks would
      //   cover the owner iframe; they are hidden while the child's point is located.
      let at = point;
      if (frame) {
        await marks.conceal?.(req.tab, req.document, true);
        try { at = await frameActs.locate(req, frame, point, raw); } finally {
          await marks.conceal?.(req.tab, req.document, false);
        }
      }
      // #12255: no witness is installed once act() has returned.
      if (frame) stage = "frame_watch";
      const witness = frame ? await frameActs.watch(req, frame, () => aborted || stop.stopped) : null;
      let seen = null;
      // #12983: the agent's pointer at the point, drawn before the input; it takes no pointer events.
      //   A banner under the point moves away; a click its Cancel button took all the same is not the user's, and
      //   the page did not get it.
      const mine = cancels.aim(req.tab, at);
      await marks.point?.(req.tab, req.document, at);
      try {
        const input = async () => {
          await drive(send, at);
          stage = "settle";
          await raw("Runtime.evaluate", {expression:"new Promise(done => setTimeout(done, 100))", awaitPromise:true})
            .catch(() => {});
        };
        await (req.pin ? pins.guarded(req, at, input, () => pressed) : input()); // #14813
        if (mine.hit) throw refuse("Obscured");
        if (witness) stage = "witness";
        // A dialog Chrome would not close leaves the page blocked: the outcome is not the one reported.
        if (!(await answered)) throw unknown("dialog_left_open", "act.dialog");
        // #12255: a click the child did not see says where the top document saw it land, if anywhere.
        if (witness) seen = await frameActs.witnessed(req, frame, witness);
      } finally {
        mine.done();
        // #12255: every other way out removes the witnesses too; witnessed uses executeScript, not raw.
        if (witness && !seen) await frameActs.witnessed(req, frame, witness);
      }
      if (seen && !seen.hit) throw unknown("click_not_witnessed", "act.witness", {landed:seen.landed});
    }
  }

  // #12983: page_type has no click point, so the pointer goes to the ref's centre, read by pageTarget as a click
  //   reads it. Only a top-document ref; a failure draws nothing and never fails the typing.
  async function pointAtRef(req) {
    if (!marks.point || req.document === null || !REF.test(req.ref)) return;
    try {
      const [hit] = await chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[req.document]},
        func:pageTarget, args:[req.ref, ...pinArg(req)]});
      if (hit?.result?.ok === true && hit.documentId === req.document) await marks.point(req.tab, req.document, hit.result);
    } catch { /* The pointer is advisory. */ }
  }

  // The ref's centre in the target document (the lease's, or a frame-scoped ref's child), via pageTarget.
  // #12446: shared by the trusted click and the script-click fallback.
  async function targetOf(req, frame) {
    const target = frame ? frame.document : req.document;
    let hit;
    try {
      [hit] = await chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[target]},
        func:pageTarget, args:[frame ? frame.childRef : req.ref, ...pinArg(req)]});
    } catch {
      if (frame) throw await frameActs.lost(req, frame);
      const now = await probe(req.tab);
      // The lease's document is still current, so the failure came from the page: the outcome is unknown.
      if (now.access && now.document === req.document) throw unknown("target_injection_failed", "act.target");
      throw refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    }
    const point = hit?.result, error = point?.error;
    if (error === "DocumentChanged") throw pins.changed(req); // #14813
    if (["StaleElement","Obscured"].includes(error)) throw refuse(error, {tab:req.tab});
    if (point?.ok !== true || hit.documentId !== target || !Number.isFinite(point.x) ||
        !Number.isFinite(point.y)) throw unknown("target_unconfirmed", "act.target.reply");
    return point;
  }

  // Why: #12446: a page where
  //   another extension's frame keeps Chrome from lending the debugger must still take a click, without
  //   weakening #11294 anywhere the trusted click can run.
  // What: true only for the trusted click's own attach refusal: DebuggerBusy at stage attach whose holder is
  //   "extension-frame" or "unknown", and not `hung` (an attach Chrome never answered). Holder
  //   "trusty-browser" (#12438, our own command still running) and every other error stay as they are.
  // Test: tests/extension/test_emulation.mjs `only an extension-frame or unknown attach refusal falls back`.
  const scriptable = error => error?.message === "DebuggerBusy" && !error.hung && error.fields?.stage === "attach" &&
    ["extension-frame","unknown"].includes(error.fields?.holder);

  // Why: the script click must never report a click that did not happen, nor hide the trusted refusal (#12446).
  // What: finds the point the trusted click would have used (`aim`, else the ref through targetOf), then
  //   injects pageScriptClick there, in the same document only, bounded by SCRIPT_WAIT. Any failure before the
  //   click script is sent answers the trusted refusal, with `fallback` naming why (snake_case of the error):
  //   nothing was clicked. Once it is sent, an unanswered, failed or unconfirmed injection is OutcomeUnknown
  //   at stage "script" (a dialog the click opened blocks it, and no debugger can answer the dialog). Success
  //   alone answers `path` "script" with the refusal's `holder`.
  // Test: tests/extension/test_emulation.mjs `an extension-frame refusal falls back to a script click`,
  //   `a script click that cannot find its point answers the refusal`,
  //   `a script click whose injection fails is OutcomeUnknown, never success`.
  const SCRIPT_WAIT = 1500;
  async function scripted(req, aim, frame, refused) {
    const target = frame ? frame.document : req.document;
    let point;
    try { point = await (aim || (() => targetOf(req, frame)))(); } catch (error) { throw unclicked(refused, error); }
    // #12983: a child frame's point is in its own viewport, so only a top-document click shows the pointer.
    if (!frame) await marks.point?.(req.tab, req.document, point);
    stopOf(req).check(); // #12983
    let hit, timer;
    const bound = new Promise(done => { timer = setTimeout(() => done(null), SCRIPT_WAIT); });
    try {
      [hit] = await Promise.race([bound.then(() => [null]), chrome.scripting.executeScript({
        target:{tabId:req.tab, documentIds:[target]}, func:pageScriptClick,
        args:[{x:point.x, y:point.y}, ...pinArg(req)]})]);
    } catch {
      throw unknown("script_injection_failed", "act.script", {stage:"script"});
    } finally { clearTimeout(timer); }
    if (hit === null) throw unknown("script_unanswered", "act.script", {stage:"script"});
    const result = hit?.result;
    if (result?.error === "DocumentChanged") throw pins.changed(req); // #14813
    if (hit?.documentId === target && ["Obscured","FrameUnreachable"].includes(result?.error)) {
      throw unclicked(refused, new Error(result.error));
    }
    if (result?.ok !== true || hit.documentId !== target) throw unknown("script_unconfirmed", "act.script.reply",
      {stage:"script"});
    const where = frame ? {frame:{id:frame.id, origin:frame.origin}} : {};
    return {document:req.document, path:"script", holder:refused.fields.holder, ...where};
  }
  // The trusted refusal, unchanged, plus why the script click did not run.
  const unclicked = (refused, error) => {
    const why = String(error?.message ?? "script_failed").replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase();
    refused.fields.fallback = /^[a-z0-9_]{1,64}$/.test(why) ? why : "script_failed";
    return refused;
  };

  // #11211: the viewport metrics (with the tab's zoom), read in the lease's document.
  async function viewOf(req) {
    let hit;
    stopOf(req).check(); // #12983: settledView (#14448) reads again and again; no read starts after a Cancel.
    try {
      [hit] = await chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[req.document]},
        func:pageView, ...(req.pin ? {args:pinArg(req)} : {})});
    } catch {
      const now = await probe(req.tab);
      if (now.access && now.document === req.document) throw unknown("view_injection_failed", "view");
      throw refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    }
    const result = hit?.result, m = result?.metrics;
    if (result?.error === "DocumentChanged") throw pins.changed(req); // #14813
    if (result?.ok !== true || hit.documentId !== req.document || !m) throw unknown("view_unconfirmed", "view.reply");
    // #14415: named for a screenshot only, whose `unshot` tells a tab that is gone; a click answers as before.
    const zoom = await chrome.tabs.getZoom(req.tab).catch(error => {
      throw req.op === "page_screenshot" ? unknown("zoom_failed", "view.zoom") : error;
    });
    const metrics = {css_width:m.css_width, css_height:m.css_height, device_pixel_ratio:m.device_pixel_ratio, zoom,
      scroll_x:m.scroll_x, scroll_y:m.scroll_y};
    if (!view(metrics)) throw unknown("view_malformed", "view.metrics");
    return metrics;
  }

  // Why: Chrome shows its debugging bar after an attach and the page shrinks for about 150 ms, so a size read in
  //   that time is wrong a moment later and the next coordinate action was refused StaleCapture (#14448).
  // What: from the first read `metrics`, reads the view again every VIEW_STEP ms until its size held for VIEW_HOLD
  //   reads in a row, and returns the last read. It ends at VIEW_WAIT ms at the latest, also while a read is
  //   unanswered; a page that never settles is then captured as it is. It sends no CDP command. Callers skip it
  //   when the debugger was attached before (`own` false). It runs inside the caller's own bound.
  // Test: tests/js/pages.test.mjs `a first screenshot waits for the page size to settle and its click is accepted`,
  //   `a page size that never settles is captured at the bound`,
  //   `a stable page costs one short hold and a held attachment none`,
  //   `a click whose own attach shrinks the page waits before it compares`; real Chromium in
  //   tests/extension/test_first_click_at.mjs.
  const VIEW_STEP = 25, VIEW_HOLD = 6, VIEW_WAIT = 800;
  const sameSize = (a, b) => a.css_width === b.css_width && a.css_height === b.css_height;
  async function settledView(req, metrics) {
    let late = false, timer;
    const over = new Promise(done => { timer = setTimeout(() => { late = true; done(null); }, VIEW_WAIT); });
    try {
      for (let held = 0; held < VIEW_HOLD;) {
        await Promise.race([over, new Promise(done => setTimeout(done, VIEW_STEP))]);
        const now = late ? null : await Promise.race([over, viewOf(req)]);
        if (!now) break;
        held = sameSize(now, metrics) ? held + 1 : 0;
        metrics = now;
      }
    } finally { clearTimeout(timer); }
    return metrics;
  }

  // Why: an agent must see what it cannot read as elements (canvas, maps, drawn controls), and a later
  //   coordinate action must know which pixels the picture showed (#11211).
  // What: probes, attaches chrome.debugger only to an accessible tab still on the lease's document (the
  //   debugging bar resizes the viewport, so the metrics are read after the attach, as a coordinate action
  //   reads them, and after an attach of our own once the size has settled, #14448),
  //   then CDP Page.captureScreenshot as PNG of the viewport. A PNG
  //   over CAPTURE_BUDGET answers CaptureTooLarge, naming its size and the limit in base64 characters (#12777);
  //   it is never retaken smaller (#11211 AC4).
  //   Bounded at 6 s; always detaches, and once it returns no leftover capture reaches a later attachment.
  //   A capture that outlasts that bound, or the whole op's SHOT_WAIT (`inTime`), refuses NotPainted (#14415).
  //   A capture Chrome refuses, or answers without an image, is `noImage`, which `unshot` then names (#14415).
  //   In a hidden tab an unanswered capture is asked for once more (`twice`, #14415).
  //   Uses the existing debugger permission only.
  // Test: tests/js/pages.test.mjs `the first png over the budget is refused CaptureTooLarge with no retake`,
  //   `a screenshot naming an element ref is refused and a moved document is refused`,
  //   `a screenshot whose attach fails on the same document answers DebuggerBusy`,
  //   `a timed-out screenshot sends no capture after it returns`,
  //   `a screenshot whose worker steps run long is refused before the broker stops waiting`,
  //   the tests named at `twice`; `png_size_reads_the_ihdr`.
  async function capture(req) {
    const changed = now => refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    if (req.document === null) throw changed(await probe(req.tab));
    const first = await probe(req.tab);
    if (!first.access || first.document !== req.document) throw changed(first);
    const debuggee = {tabId:req.tab};
    // #11294: as in act, a timed-out capture sends nothing after it returns.
    let aborted = false, halt = () => {};
    const shotOf = params => {
      if (aborted) throw unknown("capture_after_return", "capture.raw");
      stopOf(req).check(); // #12983
      return chrome.debugger.sendCommand(debuggee, "Page.captureScreenshot", params);
    };
    // #14415: an op `inTime` already answered attaches nothing.
    const late = lates.get(req);
    if (late.over) throw noFrame(req);
    // #11371: as in act, an emulated tab's attachment is shared and left attached.
    stopOf(req).check(); // #12983
    const {own, release} = await claimed(req);
    let timer;
    // #14415: no image in time is a named refusal; a bare Error here read as a lost browser and dropped the lease.
    const bound = new Promise((_, reject) => { timer = setTimeout(() => reject(noFrame(req)), 6000); });
    try {
      return await Promise.race([late.ends, bound, stopOf(req).over, shoot()]);
    } finally {
      aborted = true;
      clearTimeout(timer);
      halt(); // #14415: ends `twice`, so the marks show again whatever Chrome still owes.
      await release(own);
    }

    async function shoot() {
      let metrics = await viewOf(req);
      if (own) metrics = await settledView(req, metrics); // #14448
      // #14415: a page without a size, as in a minimized window, gives no picture; `unshot` names the refusal.
      if (!(metrics.css_width > 0 && metrics.css_height > 0)) throw noImage(req);
      const region = {x:0, y:0, width:metrics.css_width, height:metrics.css_height};
      // #12983: the capture tries to show the page without the agent's marks; a failed conceal never refuses it.
      let shot;
      try {
        // #14415: asked beside the conceal, so a visible tab waits no longer for it.
        const unseen = !aborted && hidden(req.tab);
        await marks.conceal?.(req.tab, req.document, true);
        // #14415: Chrome's own refusal and an answer without an image are named; a throw in this worker is not.
        const picture = async () => {
          const got = await shotOf({format:"png", captureBeyondViewport:false}).catch(() => null);
          if (typeof got?.data !== "string" || !got.data) throw noImage(req);
          return got;
        };
        if (await unseen) {
          const asked = twice(picture);
          halt = asked.stop;
          shot = await asked.answer;
        } else shot = await picture();
      } finally {
        await marks.conceal?.(req.tab, req.document, false);
      }
      // #11211 AC4: the first capture over the budget is refused; no downscale retry.
      if (shot.data.length > CAPTURE_BUDGET) {
        throw refuse("CaptureTooLarge", {tab:req.tab, captured_base64_chars:shot.data.length,
          limit_base64_chars:CAPTURE_BUDGET});
      }
      return {document:req.document, data:shot.data, region, metrics};
    }
  }

  // Why: a screenshot changes nothing, so a step Chrome refused is no unknown outcome and no lost browser; both used
  //   to reach the agent as BrowserDisconnected and cost the lease (#14415).
  // What: rethrows `error` of a failed capture() under its real name. For a refused or empty capture, a view Chrome
  //   would not give (`site` view...), or a document it could not reach, it looks at the tab again, after the debugger
  //   turn ended: TabNotFound when the tab is gone, DocumentChanged when the document moved, else NotPainted
  //   `capture_failed`. Every other refusal, and an unexpected exception, passes unchanged. `inTime` bounds it.
  // Test: tests/js/pages.test.mjs `a capture without an image is NotPainted capture_failed, never a lost browser`,
  //   `a failed screenshot names a tab that is gone and a document that changed`,
  //   `an unexpected exception in a screenshot still answers worker_exception`.
  const noImage = req => refuse("NotPainted", {tab:req.tab, reason:"capture_failed"});
  const VIEW_SITES = ["view","view.reply","view.zoom","view.metrics"];
  async function unshot(req, error) {
    const {reason, site, access} = error?.fields ?? {};
    const unreached = error?.message === "DocumentChanged" && access === false;
    const failed = error?.message === "NotPainted" ? reason === "capture_failed"
      : error?.message === "OutcomeUnknown" && VIEW_SITES.includes(site);
    if (!(unreached || failed) || lates.get(req).over) throw error;
    try { await chrome.tabs.get(req.tab); } catch { throw refuse("TabNotFound", {tab:req.tab}); }
    if (unreached) throw error;
    stopOf(req).check(); // #12983: no script for a cancelled screenshot.
    const now = await probe(req.tab);
    if (now.access && now.document === req.document) throw noImage(req);
    throw refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
  }

  // #11211: the point of a coordinate action, refused StaleCapture when the viewport metrics (read after the
  //   attach, as the capture read them) differ from the capture's, OutOfViewport when it lies outside.
  // #14448: its own attach can bring the debugging bar back, so a size that differs then is compared once settled.
  const atPoint = req => async own => {
    let metrics = await viewOf(req);
    if (own && !sameSize(metrics, req.metrics)) metrics = await settledView(req, metrics);
    if (!VIEW.every(k => metrics[k] === req.metrics[k])) throw refuse("StaleCapture", {tab:req.tab});
    if (!(req.x < metrics.css_width && req.y < metrics.css_height)) throw refuse("OutOfViewport", {tab:req.tab});
    return {ok:true, x:req.x, y:req.y};
  };

  // Why: a static page in a hidden tab draws no frame, and a capture alone there can wait forever for one; a second
  //   request while the first still waits makes Chrome answer both (#14415). A capture that ends before the one
  //   that matters does not help: it can use up the only frame.
  // What: calls `send()` and, if it is unanswered after SECOND_SHOT ms, calls it once more. `answer` resolves with
  //   the first success, whichever request gave it, and rejects when every request sent has failed, or at `stop()`,
  //   after which nothing is sent. Later answers and errors are swallowed. A request answered in time costs nothing
  //   extra. The caller bounds the wait and calls `stop` when it ends.
  // Test: tests/js/pages.test.mjs `a hidden tab's unanswered screenshot is asked for once more`,
  //   `a screenshot answered at once sends exactly one request`,
  //   `a screenshot no request answers is refused and sends nothing more`,
  //   `a failed request leaves the picture to the other one`,
  //   `a hidden tab's read asks once more for an unanswered frame`; real Chromium in
  //   tests/extension/test_hidden_screenshot.mjs and test_hidden_read.mjs.
  const SECOND_SHOT = 300;
  function twice(send) {
    let stop;
    const answer = new Promise((resolve, reject) => {
      let open = 0, second;
      const end = (settle, value) => { clearTimeout(second); settle(value); };
      stop = () => end(reject, unknown("capture_after_return", "capture.raw"));
      const ask = async () => {
        open++;
        try { end(resolve, await send()); } catch (error) { if (--open === 0) end(reject, error); }
      };
      second = setTimeout(ask, SECOND_SHOT);
      ask();
    });
    return {answer, stop};
  }

  // #12440: true when the tab's top document is hidden: a background tab, or a minimized or covered window.
  async function hidden(tabId) {
    try {
      const [hit] = await chrome.scripting.executeScript({target:{tabId, frameIds:[0]}, func:pageProbe});
      return hit?.result?.[3] === "hidden";
    } catch { return false; }
  }

  // Why: a hidden tab draws no frames, so a streamed page's Suspense swap (React's `$RC` reveal, which waits on
  //   a rendering frame) never runs and a read returns the loading fallback (#12440).
  // What: takes the tab's debugger turn (TrustyEmulation.claim) and sends one CDP Page.captureScreenshot
  //   (once more if it stays unanswered: `twice`, #14415), whose image it discards: Chrome draws a frame for it
  //   without activating the tab or focusing its window, and the frame runs the page's animation-frame callbacks. A JPEG at quality 1 with no clip is the cheapest
  //   form of the capture page_screenshot already takes (a clip would set a device-metrics override). Bounded at
  //   PAINT_WAIT, claim included; it never throws. Returns null after a frame, else why none was forced:
  //   "debugger_busy" (the attach was refused), "timed_out" or "capture_failed"; page_read then refuses
  //   NotPainted (#12440). The turn ends, detaching an attachment of its own, before it returns or, after a
  //   timeout, once the claim resolves.
  // Test: tests/js/pages.test.mjs `a read of a hidden tab forces one frame before it reads`,
  //   `a read of a visible tab never attaches the debugger`,
  //   `a read of a hidden tab that forces no frame refuses NotPainted and never reads`,
  //   `a read whose frame capture hangs refuses NotPainted after the bound and detaches`,
  //   `a hidden tab's read asks once more for an unanswered frame`,
  //   `a read no frame request answers is refused and sends nothing more`; real Chromium in
  //   tests/extension/test_streamed_read.mjs and test_hidden_read.mjs.
  const PAINT_WAIT = 2000;
  async function painted(req) {
    const tabId = req.tab;
    let turn = null, ended = false, late = false, timer, asked = null;
    const end = async () => {
      if (!turn || ended) return;
      ended = true;
      await turn.release(turn.own);
    };
    const work = (async () => {
      try { turn = await TrustyEmulation.claim(tabId); } catch { return "debugger_busy"; }
      if (late || stopOf(req).stopped) { await end(); return "timed_out"; } // #12983
      asked = twice(async () => chrome.debugger.sendCommand({tabId}, "Page.captureScreenshot",
        {format:"jpeg", quality:1, captureBeyondViewport:false}));
      await asked.answer;
      return null;
    })().catch(() => "capture_failed");
    const bound = new Promise(done => {
      timer = setTimeout(() => { late = true; done("timed_out"); }, PAINT_WAIT);
    });
    try { return await Promise.race([work, bound, stopOf(req).over]); } finally {
      clearTimeout(timer);
      asked?.stop(); // #14415: no second request once the wait has ended.
      await end();
    }
  }

  const domRead = doms?.worker({refuse, framesOf, landed}); // #14814
  const run = {
    // #14980: the version Chrome has loaded and the id of the code it runs (#15003: an upgrade with Chrome closed
    //   changes the first alone), for `trusty-browser check`; asks no tab.
    // Test: tests/js/assets_status.test.mjs `link_check answers the loaded version and asks no tab`,
    //   `older code under the new manifest answers link_check with another id than the current code`.
    link_check() {
      const {version, version_name} = chrome.runtime.getManifest();
      return {version:version_name ?? version, code:deps.code};
    },
    async page_tabs(req, row) {
      let tabs;
      if (row.scope === "tab") {
        try { tabs = [await chrome.tabs.get(row.tab)]; } catch { throw refuse("TabNotFound", {tab:row.tab}); }
      } else tabs = await chrome.tabs.query({});
      const entries = await Promise.all(tabs.map(async t => {
        const seen = await probe(t.id);
        return {tab:t.id, window:t.windowId, index:t.index, active:t.active === true,
          access:seen.access, origin:seen.origin, title:seen.title};
      }));
      return {tabs:entries};
    },
    page_tab:req => probe(req.tab),
    async page_read(req) {
      await landed(req.tab);
      // #12440: a hidden tab draws one frame first, so a streamed swap waiting on a frame has run. A read that
      //   could not force one refuses NotPainted with the `reason`: its DOM may still hold a loading fallback,
      //   so it is never answered ok.
      const unhidden = !await hidden(req.tab);
      stopOf(req).check(); // #12983: no debugger for a cancelled read.
      const unpainted = unhidden ? null : await painted(req);
      if (unpainted) throw refuse("NotPainted", {tab:req.tab, reason:unpainted});
      const options = {scope_ref:req.scope_ref, max_chars:req.max_chars, viewport_only:req.viewport_only,
        include_text:req.include_text, ...(req.include_text ? {mark:newMark()} : {}), // #14812
        ...(req.attributes ? {attributes:true} : {})}; // #12777
      if (FRAME_REF.test(req.scope_ref ?? "")) return frameScoped(req, "read", "scope_ref", options);
      // #11301: an unscoped read also reads the granted cross-origin child frames, which share half the budget.
      const plan = req.scope_ref === null ? await framesOf(req.tab, req.include_text) : null;
      const many = plan !== null && (plan.frames.length > 0 || plan.denied.length > 0);
      const budget = Math.min(READ_LIMIT, req.max_chars);
      const share = many ? Math.floor(budget / 2 / Math.max(1, plan.frames.length)) : 0;
      let hit;
      try {
        [hit] = await chrome.scripting.executeScript({target:topOf(req), func:pageInspect,
          args:["read", 512, {...options, ...(many ? {max_chars:budget - share * plan.frames.length} : {}),
            ...(req.pin ? {pin:req.pin.url} : {})}]}); // #14813
      } catch { throw await needed(req.tab); }
      const result = hit?.result;
      if (result?.error === "DocumentChanged") throw pins.changed(req); // #14813
      if (result?.error === "StaleElement") throw refuse("StaleElement", {tab:req.tab});
      if (!result || typeof hit.documentId !== "string" || typeof result.origin !== "string") throw await needed(req.tab);
      await deps.remember(req.tab, result.origin);
      const base = {document:hit.documentId, origin:result.origin, url:result.url, title:result.title,
        text:result.text, elements:result.elements, truncated:result.truncated, ...tally([result.text_omitted]), ...marked(options)};
      if (!many || hit.documentId !== plan.top.documentId) return fit(base, "elements", budget);
      return withFrames(req, base, plan, "read", {...options, max_chars:Math.max(1, share)}, 500, budget);
    },
    // #11357: a read like page_read, of matches only.
    async page_find(req) {
      if (req.role === null && req.name === null && req.text === null) throw refuse("InvalidRequest");
      await landed(req.tab);
      const terms = {role:req.role, name:req.name, text:req.text, within_ref:req.within_ref, limit:req.limit,
        ...(req.attributes ? {attributes:true} : {})}; // #12777
      if (FRAME_REF.test(req.within_ref ?? "")) return frameScoped(req, "find", "within_ref", terms);
      const plan = req.within_ref === null ? await framesOf(req.tab) : null;
      let hit;
      try {
        [hit] = await chrome.scripting.executeScript({target:topOf(req), func:pageInspect,
          args:["find", 512, {...terms, ...(req.pin ? {pin:req.pin.url} : {})}]}); // #14813
      } catch { throw await needed(req.tab); }
      const result = hit?.result;
      if (result?.error === "DocumentChanged") throw pins.changed(req); // #14813
      if (result?.error === "StaleElement") throw refuse("StaleElement", {tab:req.tab});
      if (!result || typeof hit.documentId !== "string" || typeof result.origin !== "string" ||
          !Array.isArray(result.matches)) throw await needed(req.tab);
      await deps.remember(req.tab, result.origin);
      const base = {document:hit.documentId, origin:result.origin, matches:result.matches, truncated:result.truncated === true};
      if (!plan || !(plan.frames.length || plan.denied.length) || hit.documentId !== plan.top.documentId) return base;
      return withFrames(req, base, plan, "find", {...terms, within_ref:null}, req.limit, READ_LIMIT);
    },
    // #12446: both clicks name their path and may fall back to a script click after a refused attach.
    page_click:req => act(req, trusted.click, undefined, true),
    page_click_at:req => act(req, trusted.click, atPoint(req), true),
    // #11211: a trusted click focuses the point, then CDP Input.insertText types as one trusted input.
    page_type_at:req => act(req, async (send, point) => {
      await trusted.click(send, point);
      // #14813: the text goes in where the address is checked. The harmless command refuses once act() has returned.
      if (req.pin) { await send("Page.enable"); return typable(req, point); }
      // #12246: the focus the click left is checked as the last step before the text is sent.
      await send("Input.insertText", {text:req.text}, () => typable(req, point));
    }, atPoint(req)),
    page_screenshot:req => capture(req).catch(error => unshot(req, error)), // #14415
    // #11208: a new background tab; the broker leases it to the session that asked.
    // Test: tests/js/pages.test.mjs `a tab that fails after it is created is closed and answers OutcomeUnknown`.
    async page_open_tab(req, row) {
      if (row.scope === "tab") throw refuse("OutOfScope");
      if (!urlAllowed(req.url)) throw refuse("InvalidUrl");
      const made = await chrome.tabs.create({url:req.url, active:false});
      try {
        const wait = settle(made.id, 5000, true);
        try { if ((await chrome.tabs.get(made.id)).status === "complete") wait.cancel(); } catch { wait.cancel(); }
        await wait.done;
        // #12983: once loaded, the tab joins the agent's group and shows the banner; this never fails the op.
        await marks.working?.(made.id, req.grant, {opened:true});
        await deps.remember(made.id, new URL(req.url).origin);
        const {access, document, origin, title} = await probe(made.id);
        return {tab:made.id, window:made.windowId, access, document, origin, title};
      } catch (error) {
        // #11211 review: a tab the broker will never lease is closed, not left open; the answer stays unknown.
        await chrome.tabs.remove(made.id).catch(() => {});
        throw error;
      }
    },
    // #11208: the broker sends this only for a tab the session opened; a tab grant never closes its tab.
    async page_close_tab(req, row) {
      if (row.scope === "tab") throw refuse("OutOfScope", {tab:req.tab});
      try { await chrome.tabs.remove(req.tab); } catch { throw refuse("TabNotFound", {tab:req.tab}); }
      return {closed:true};
    },
    async page_type(req) {
      await pointAtRef(req); // #12983
      return inject(req, pageKeys, at => [at, "type", req.text]);
    },
    async page_replace_text(req) { // #14053
      await pointAtRef(req); // #12983
      return inject(req, globalThis.TrustyPageText.pageReplaceText, at => [at, req.find, req.replace, req.occurrence]);
    },
    page_press:req => inject(req, pageKeys, at => [at, "press", {key:req.key, modifiers:req.modifiers}]),
    page_scroll(req) {
      if ((req.to === "element") !== (req.ref !== null)) throw refuse("InvalidRequest");
      return inject(req, pageScroll, at => [req.to, at, req.wait_ms]);
    },
    page_upload:req => inject(req, pageSetFiles, at => [at, req.files]),
    // Why: a download the page starts must be visible to the agent, never another site's (#11289).
    // What: lists the 20 newest Chrome downloads whose referrer, URL or final URL has the tab's current
    //   origin (a blob: URL counts as its creator's origin). Needs page access; without the downloads
    //   permission it answers InvalidOperation.
    // Test: tests/test_worker.mjs `downloads are listed only for the tab's origin`.
    async page_downloads(req) {
      if (typeof chrome.downloads?.search !== "function") throw refuse("InvalidOperation");
      const seen = await probe(req.tab);
      if (!seen.access) throw await needed(req.tab);
      const originOf = url => { try { return new URL(url).origin; } catch { return null; } };
      const items = await chrome.downloads.search({orderBy:["-startTime"], limit:200});
      const downloads = items
        .filter(d => [d.referrer, d.url, d.finalUrl].some(u => u && originOf(u) === seen.origin))
        .slice(0, 20)
        .map(d => ({id:d.id, path:String(d.filename || "").slice(0, 4096),
          url:String(d.finalUrl || d.url || "").slice(0, 2048), mime:String(d.mime || "").slice(0, 255),
          state:String(d.state || ""), bytes:Number(d.bytesReceived) || 0,
          total:Number(d.totalBytes) || 0, error:d.error ? String(d.error) : null,
          started:String(d.startTime || "")}));
      return {origin:seen.origin, downloads};
    },
    page_select:req => inject(req, pageSelect, at => [at, req.value]),
    page_hover:req => inject(req, pageHover, at => [at]),
    page_drag:req => inject(req, pageDrag, at => [at, req.target]),
    async page_navigate(req) {
      if (!urlAllowed(req.url)) throw refuse("InvalidUrl");
      const wait = settle(req.tab);
      halts(req, wait); // #12983
      try { await chrome.tabs.update(req.tab, {url:req.url}); } catch {
        wait.cancel();
        throw refuse("TabNotFound", {tab:req.tab});
      }
      await deps.remember(req.tab, new URL(req.url).origin);
      return arrived(req.tab, wait);
    },
    page_back:req => step(req, "goBack"), page_forward:req => step(req, "goForward"),
    page_reload:req => step(req, "reload"),
    page_emulate(req) {
      const done = TrustyEmulation.apply(req).then(state => cancels.noted(req.tab, state));
      // #12983: an emulation that lands after the Cancel's own reset goes too.
      stopOf(req).hook(() => done.catch(() => {}).then(() => TrustyEmulation.reset(req.tab)));
      return done;
    },
    page_timing(req) { // #13486
      stopOf(req).hook(() => TrustyTiming.cancel(req.tab)); // #12983
      return TrustyTiming.observe(req, {probe, hidden, claim:TrustyEmulation.claim, stopped:() => stopOf(req).stopped});
    },
    page_capture_network(req) {
      // #12983: cancel.js ends a running capture; `stopped` covers one that has not begun to record.
      return netcap.capture(req, {probe, claim:TrustyEmulation.claim, stopped:() => stopOf(req).stopped,
        headers:TrustyEmulation.headers, bypass:TrustyEmulation.bypass}); // #13580, #14102
    },
    page_capture_fetch:req => netcap.fetch(req), // #13580
    page_dom:req => domRead(req), // #14814
    page_console_read:req => consoles.read(req, {probe, granted, claim:TrustyEmulation.claim,
      stopped:() => stopOf(req).stopped, headers:TrustyEmulation.headers, bypass:TrustyEmulation.bypass}), // #11213
    // #11293: focus changes browser-wide state, so a tab grant may not switch even to its own tab.
    async page_switch(req, row) {
      if (row.scope === "tab") throw refuse("OutOfScope", {tab:req.tab});
      let shown;
      try { shown = await chrome.tabs.update(req.tab, {active:true}); } catch { throw refuse("TabNotFound", {tab:req.tab}); }
      let focused = true;
      try { await chrome.windows.update(shown.windowId, {focused:true}); } catch { focused = false; }
      return {window:shown.windowId, focused};
    },
  };

  // #14102: `live` answers whether the port `req` came on still stands.
  // #12983: a command on a tab ends at the user's Cancel at once: `served` goes on alone, and its hooks and checks
  //   stop what it can still stop. page_headers is not raced, since the broker reads an unfinished answer to it as a
  //   lost one: its set ends by headers.js `cancelled`. page_open_tab has no banner before its tab has loaded.
  // Test: tests/js/cancel.test.mjs.
  async function command(req, live = () => true) {
    const spec = SPECS[req.op];
    if (!spec) throw refuse("InvalidOperation");
    // #12777: the broker names `attributes` only when it is true, so an older extension still reads.
    if (spec.attributes && !Object.hasOwn(req, "attributes")) req = {...req, attributes:false};
    // #12437: a typing op no longer carries `secret_origins`; the key now refuses like any unknown key.
    const pinned = Object.hasOwn(req, "pin"); // #14813
    const keys = ["id","op","email","grant", ...(pinned ? ["pin"] : []), ...Object.keys(spec)];
    if (Object.keys(req).length !== keys.length || !keys.every(k => Object.hasOwn(req, k)) ||
        typeof req.email !== "string" || typeof req.grant !== "string" || !req.grant ||
        !Object.entries(spec).every(([k, ok]) => ok(req[k]))) throw refuse("InvalidRequest");
    if (pinned) pins.admit(req);
    if (!("tab" in spec) || req.op === "tab_mark") return served(req, spec, live);
    if (req.op === "page_console_stop") return consoleStop(req);
    const stop = cancels.start(req.tab);
    stops.set(req, stop);
    if (req.op === "page_console_read") consoles.begin(req); // #11213: a stop finds it from here on.
    try {
      return await (req.op === "page_headers" ? headered(req, live, stop) : Promise.race([served(req, spec, live), stop.over]));
    } finally {
      stop.end();
      if (req.op === "page_console_read") consoles.end(req);
      // #12983: a banner it drew after the end took the others goes, unless another command in the tab needs its
      //   button; then the last command that no longer stands takes it.
      if (fallen(req, live) && !cancels.busy(req.tab)) marks.clear?.(req.tab, req.grant).catch(() => {});
    }
  }
  // #11213: the stop comes before every wait and check of a tab op, since it only ends the grant's own read.
  async function consoleStop(req) {
    if (await deps.identity() !== req.email) throw refuse("ProfileMismatch");
    const stopped = consoles.cancelRead(req.grant, req.tab);
    await headers?.free(req.tab); // #14102 N1: the answer follows the rule of every op on a held-back tab.
    return {id:req.id, ok:true, email:req.email, result:{stopped}, tab:req.tab};
  }
  // #14102: takes its tab's queue before any wait, needs no row for a clear, and draws nothing into the page.
  async function headered(req, live, stop) {
    cancels.admit(req);
    // #12983: a set the user cancelled is refused and leaves no rule; a clear goes on.
    const over = () => stop.stopped && req.origin !== null;
    let result;
    try {
      result = await headers.command(req, {identity:deps.identity, grant:deps.grant, live:() => live() && !over()});
    } catch (error) { throw over() ? cancels.refusal(req.tab) : error; }
    if (over()) throw cancels.refusal(req.tab);
    return {id:req.id, ok:true, email:req.email, result:cancels.noted(req.tab, result), tab:req.tab};
  }
  async function served(req, spec, live) {
    if (await deps.identity() !== req.email) throw refuse("ProfileMismatch");
    if (req.op === "grant_end") {
      ends.add(req.grant);
      const gone = headers?.ended(req.grant); // #14102: first, so no set of the grant installs from here on.
      // #13580, #12983: its capture and any buffer it left end too, before any wait below, which would hold the tab.
      const captured = netcap?.cancelGrant(req.grant);
      consoles?.cancelGrant(req.grant); // #11213
      doms?.cancelGrant(req.grant); // #14814
      // grant_end refuses only a malformed frame or another account; an unknown grant is already ended.
      try { await deps.ended(req.grant, req.last); } catch { /* The next acknowledgement prunes the row. */ }
      // #11371, #13486: the grant's emulation is reset and its observation, if any, ends.
      await TrustyEmulation.resetGrant(req.grant); await TrustyTiming.cancelGrant(req.grant);
      await captured;
      await gone;
      await marks.ended?.(req.grant); // #12983: the grant's work ends, so its banners go.
      return {id:req.id, ok:true, email:req.email, result:"ended"};
    }
    const row = await deps.grant(req.grant);
    if (!row) throw refuse("UnknownGrant");
    if ("tab" in spec) {
      if (row.scope === "tab" && req.tab !== row.tab) throw refuse("OutOfScope", {tab:req.tab});
      if (req.op === "tab_mark") { // #12983: touches no page state, so a cancelled or held tab takes it too.
        stands(req, live); // A mark of a lost link says nothing of who works here now.
        marks.named?.(req.tab, req.on ? req : null);
        return {id:req.id, ok:true, email:req.email, result:true, tab:req.tab};
      }
      // #14815: the lease went to another session. Touches no page, so it asks nothing of the tab.
      if (req.op === "page_dom_stop") {
        doms.cancelTab(req.tab);
        return {id:req.id, ok:true, email:req.email, result:true, tab:req.tab};
      }
      try { await chrome.tabs.get(req.tab); } catch { throw refuse("TabNotFound", {tab:req.tab}); }
      cancels.admit(req); // #12983: a tab the user cancelled.
      if (req.op === "page_tab") await cancels.settled(req.tab);
      await headers?.free(req.tab); // #14102 N1: no op on a tab an earlier set may still reach.
      await TrustyEmulation.guard(req); // #11371: another grant never sees this tab emulated.
    }
    // #14813: a pinned command draws no banner, and does nothing, on another page.
    const result = await (req.pin ? pins.during(req, () => begun(req, row, spec, live)) : begun(req, row, spec, live));
    return {id:req.id, ok:true, email:req.email, result, ...("tab" in spec ? {tab:req.tab} : {})};
  }
  // The tab is checked: marks it and runs the op.
  async function begun(req, row, spec, live) {
    if ("tab" in spec) {
      // #12983: the tab the agent acts on shows the banner but keeps its own group (AC3); this never fails the op.
      const extra = ["page_capture_network", "page_console_read"].includes(req.op) ? req.window_ms : 0;
      if (!UNMARKED.includes(req.op)) await marks.working?.(req.tab, req.grant, {extra});
      stopOf(req).check(); // #12983: the user can press Cancel as soon as the banner shows.
    }
    stands(req, live);
    if (req.op === "page_tab") {
      cancels.selected(req.tab, stopOf(req));
      marks.forget?.(req.tab); // #12983: the broker names the new holder next, when it knows it.
    }
    return run[req.op](req, row);
  }
  // Why: the steps before and around a capture (header release, banner, debugger turn, attach) can add up to more
  //   than the broker's 8 s PAGE_WAIT, which answers BrowserDisconnected `reply_timeout` (#14415).
  // What: runs `command`; a page_screenshot not answered SHOT_WAIT after it arrived refuses NotPainted. `lates`
  //   tells `capture`, which then sends no capture and ends its debugger turn. Every other op is unchanged.
  // Test: tests/js/pages.test.mjs `a screenshot whose worker steps run long is refused before the broker stops waiting`.
  const SHOT_WAIT = 7000, lates = new WeakMap();
  const noFrame = req => refuse("NotPainted", {tab:req.tab, reason:"timed_out"});
  async function inTime(req, live) {
    if (req.op !== "page_screenshot") return command(req, live);
    const late = {over:false};
    let timer;
    late.ends = new Promise((_, reject) => {
      timer = setTimeout(() => { late.over = true; reject(noFrame(req)); }, SHOT_WAIT);
    });
    lates.set(req, late);
    try { return await Promise.race([command(req, live), late.ends]); } finally { clearTimeout(timer); }
  }
  // A refusal carries only the fields the contract lets accompany an error.
  // An unexpected exception never relays Chrome's text (it can carry a URL): a command that may have
  // changed the page answers OutcomeUnknown, any other BrowserDisconnected with reason `worker_exception`
  // and the op as its `site` (#13580: a bare BrowserDisconnected read like a lost browser link).
  // Test: tests/js/netcapture.test.mjs `an unexpected exception in a read op names worker_exception and its site,
  //   never a bare BrowserDisconnected`.
  function failure(req, error) {
    if (!error?.fields) {
      if (req.op === "page_headers") return {id:req.id, ok:false, error:"HeadersFailed"}; // #14102 D2
      const acting = ["page_click","page_hover","page_type","page_replace_text","page_press","page_select","page_scroll","page_navigate",
        "page_upload","page_back","page_forward","page_reload","page_drag","page_emulate","page_open_tab",
        "page_close_tab","page_click_at","page_type_at"].includes(req.op);
      // #12255: the unexpected exception is named by its site, never by Chrome's text.
      return acting ? {id:req.id, ok:false, error:"OutcomeUnknown", reason:"exception", site:"failure"}
        : {id:req.id, ok:false, error:"BrowserDisconnected", reason:"worker_exception",
          site:Object.hasOwn(SPECS, req.op) ? req.op : "failure",
          // #14034: the class token only; absent where netcapture.js is not loaded (some unit tests).
          ...(netcap?.exceptionClass ? {exception:netcap.exceptionClass(error)} : {})};
    }
    const fields = Object.fromEntries(Object.entries(error.fields || {}).filter(([k]) => RELAYED.includes(k)));
    return {id:req.id, ok:false, error:error.message, ...fields};
  }
  // #14813: how many other sites have a frame in the tab that no read may enter, by the rules of a read; null when the
  //   page did not answer. The origins stay here: a page chooses them, so they are no text for the panel.
  //   #14814: the line says "cannot read", so a site counts only when a frame of it surely stays unread and none is read.
  //   The reply names the unclear ones.
  const deniedFrames = async tabId => {
    const found = await framesOf(tabId);
    return found && Math.min(DENIED_FRAMES, [...found.closed].filter(origin => !found.frames.some(f => f.origin === origin)).length);
  };
  return {command:inTime, failure, probe, deniedFrames, handles:op => Object.hasOwn(SPECS, op)};
};

