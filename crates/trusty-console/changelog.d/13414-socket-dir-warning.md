Added
- At startup the console logs the ask-socket directory it dials and how many `trusty-agents-*.sock` files it holds, and warns, naming `TRUSTY_DATA_DIR_OVERRIDE` when set, when that directory is missing or holds no socket (#13414). Asks then answer 503 "assistant not running" (#13402). The console does not create the directory.
