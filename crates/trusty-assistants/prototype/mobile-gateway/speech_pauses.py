"""Where a spoken reply may pause: between sentences, never inside a number, a name or a quote."""
import re

# Common abbreviations of four or more letters: the "." after them may not end a sentence.
ABBREVIATIONS = frozenset("""
    appt approx ariz asst assn assoc atty benj bldg blvd brig bros calif capt cert chap chas cmdr colo comdr conn
    corp dept dist elec engr esqs estd excl figs gens geog govt hosp incl inst intl lieut mass messrs mich minn misc
    miss natl nebr okla penn pres prof profs prov regt reps resp robt secs secy sens sept supp supt temp tenn thos
    thur thurs treas tues univ vols wash weds mgmt phys proc revd suppl""".split())
OTHER_QUOTES = re.compile("[‹›‚‛‟「」『』]")  # a text with one of these has no pause
MAX_PAUSES = 200  # each pause costs a provider request and adds silence


def without_quotes(text):
    """`text` with each quote overwritten by "#", at the same length; "" if the marks do not pair or are not known here."""
    if OTHER_QUOTES.search(text):
        return ""
    pieces, end, start = [], 0, None
    for mark in re.finditer('["“”„«»]', text):
        before, after = text[max(mark.start() - 1, 0):mark.start()], text[mark.end():mark.end() + 1]
        opens = mark[0] in "“„«" or mark[0] == '"' and (not before.strip() or before in "([—–-") and bool(after.strip())
        closes = mark[0] in "”»" or mark[0] == '"' and bool(before.strip()) and not after.isalnum()
        if opens == closes or opens != (start is None):
            return ""
        if opens:
            start = mark.start()
        else:
            pieces += [text[end:start], "#" * (mark.end() - start)]
            end, start = mark.end(), None
    # A single mark may be an apostrophe, so everything from the first opening one to the last closing one counts.
    return "" if start is not None else re.sub(
        r"(?<!\w)['‘’](?=\S)(?:.*['’](?!\w)|.*)", lambda quote: "#" * len(quote[0]),
        "".join(pieces) + text[end:], count=1, flags=re.DOTALL)


# Why: silence inside a number, a name or a quote would change how the reply is understood.
# What: cuts `text` after a paragraph, and after "." or "?" behind a word of four letters that is no listed
# abbreviation, before a capital letter. In doubt there is no cut. "!" is no place: it can belong to a name.
# After `MAX_PAUSES` cuts the rest is one part, which `passages` splits as it does without a pause.
# Test: `test_safe_places`, `test_no_pause_in_doubt`, `test_the_number_of_pauses_is_bounded_and_nothing_is_lost`,
# `test_every_word_is_kept_in_order`
def pause_parts(text):
    parts, start = [], 0
    for place in re.finditer(r"\n\s*\n|(?<![\w.@/\\])([^\W\d_]{4,})[.?]\s+(?=(\S))", without_quotes(text)):
        paragraph = place[1] is None or re.search(r"\n\s*\n", place[0])
        if not paragraph and (place[1].casefold() in ABBREVIATIONS or not place[2].isupper()):
            continue
        parts.append(text[start:place.end()].strip())
        start = place.end()
        if len(parts) == MAX_PAUSES:
            break
    return [part for part in [*parts, text[start:].strip()] if part]
