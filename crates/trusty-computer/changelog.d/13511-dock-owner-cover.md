Fixed
- Another app's window at the Dock's window layer (20) now covers its whole frame on the drag and scroll paths. Before, any window at that layer was taken as the Dock and covered only the 160-point edge bands, so a drag could run under its middle. Only a window whose owner runs the system Dock executable (read from the kernel) is reduced to the edge bands (#13511).
