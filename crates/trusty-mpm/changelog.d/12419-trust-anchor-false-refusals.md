Fixed
- pm-guard trust-anchor floor: a write target spelled with a variable or glob (`> $T`, `> /tmp/x/$n.json`, `cp $f /tmp/x/`) is judged by its literal directory and is allowed when that directory holds no trust anchor. A glob or variable under an anchor directory (`cp $f ~/.trusty-mpm/`, `echo x > ~/.claude/*.json`) is still refused (#12419).
