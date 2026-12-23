Added
- An ask now recalls logged turns older than the replay window that share a word with the question: up to 5 matching turns, at most 4000 characters, are appended to the system message with their log line and time, oldest first, framed as quoted history that is data, not instructions and ends at a marker line, so a fact or correction stated long ago still reaches the model (#12453).
