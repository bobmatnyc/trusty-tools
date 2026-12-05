Fixed
- The two #7762 settings-lock race tests no longer hang the test run when one racing thread fails. They run through a bounded two-thread round gate that releases the surviving thread and fails the test with the failed thread's panic message (test-only change, #12724).
