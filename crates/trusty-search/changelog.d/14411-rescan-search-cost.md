Fixed

- Known cost: searches are slower during a large rescan. While 1,024 files were rescanned, the median search time rose from 8-9 ms to 127-182 ms, the 95th percentile from 0.23-0.37 s to 1.6-2.4 s, and the slowest search from 1.4 to 2.4 seconds. 28 of 66 answers carried the mark above. Searches while no rescan runs are as fast as before (three runs per side, release build, index of 165,000 chunks, test embedder, one search at a time) (Refs #14411).
