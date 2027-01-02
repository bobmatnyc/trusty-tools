Fixed

- When a paired extension's pairing fails before the broker acknowledges it, with no refusal (a timeout, a closed connection, a bad broker proof or reply, or a port that does not open), the popup now shows the failure in its status line instead of staying empty. The next acknowledgement, a refusal or an unpair clears the message. Reload the extension in `chrome://extensions` to load it (#11529).
