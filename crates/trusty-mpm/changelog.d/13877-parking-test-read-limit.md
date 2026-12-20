Changed

- the idle-parking detector takes its read limit as an argument so its positive-control test no longer races the 300 ms limit on a loaded runner; the production limit and behaviour are unchanged ([#13877](https://github.com/bobmatnyc/trusty-tools/issues/13877))
