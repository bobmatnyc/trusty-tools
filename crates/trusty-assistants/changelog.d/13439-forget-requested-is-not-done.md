Fixed

- A confirmed forget now ends the reply with "I've forgotten that." when the assistant's own words only asked for the removal ([#13439](https://github.com/bobmatnyc/trusty-tools/issues/13439)). A reply such as "I've requested that your favourite colour be removed from my memory" counted as a done claim, so the completion line was left out. Requested and subjunctive phrasings ("I've requested", "I asked", "should be removed", "to be deleted") no longer count; a past-tense reply such as "I've removed it" or "It has been deleted" still gets no second line.
