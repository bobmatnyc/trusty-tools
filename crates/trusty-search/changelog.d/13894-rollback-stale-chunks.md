Fixed

- A file that was changed or deleted while a reindex was stopped and rolled back no longer keeps its old chunks after the next reindex. The rollback kept the stopped run's in-memory chunk list, so the next reindex did not find the old chunks to remove, and search could return outdated text ([#13894](https://github.com/bobmatnyc/trusty-tools/issues/13894))
