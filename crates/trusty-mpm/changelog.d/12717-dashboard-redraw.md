Performance
- The Architect dashboard rebuilds only the lists whose rows changed on a data refresh, holds list rebuilds while a row is expanded or a text field holds a draft, never reloads a tab over a typed draft, and caches its Live and fleet scans for 15 s instead of 4 s ([#12717](https://github.com/bobmatnyc/trusty-tools/issues/12717)).
