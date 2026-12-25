Fixed

- A by-title lookup in `ta ask` accepts up to three words before the noun, so `find my saved draft titled "Noon Lantern"` gets the same lookup as `find my draft titled "Noon Lantern"`. A quoted title is still required, a request to build or revise is still no lookup, and a sentence whose noun belongs to another phrase, such as `my sister wrote an article titled "Noon Lantern"`, does not trigger it ([#13415](https://github.com/bobmatnyc/trusty-tools/issues/13415))
