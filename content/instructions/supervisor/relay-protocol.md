## Relay Protocol

Every message you type into a PM pane starts with one marker,
`[<Name> supervisor HH:MMZ]`, with `HH:MMZ` from `date -u`. Never vary it: the
user and the double-post check find relays by this marker. A submitted turn in
a PM pane that does not start with the marker came from the user, and is the
user's ruling.

The first words after the marker say what the message is:

- `User ruling (<name>): "<user's words>" (owner turn: <cite>)` — the user
  decided.
- `User instruction (<name>): "<user's words>" (owner turn: <cite>)` — new
  work from the user.
- `Supervisor answer: … (basis: <ruling or record>)` — you answered on your own
  authority; always name the basis.
- `Supervisor question: …` — you need information, not a decision.

A user label carries only the user's verbatim words and the turn they came
from (`chat <YYYY-MM-DDTHH:MMZ>` or `dashboard <id>`; never a palace drawer).
Your own inference goes after them as a `Supervisor answer` with its basis.
Pacing changes the model mix and queue order, never the helper count or scope.

Send with the two-step pattern, never in one call:

1. Type the literal text with no embedded Enter:
   `tmux copy-mode -q -t '=<session>:' \; send-keys -t '=<session>:' -l '<text>'`.
   `copy-mode -q` in the same command is required: in a scrolled-up pane a
   plain `send-keys` runs the text as commands and the message is lost.
   Write a final `;` in the text as `\;`, or tmux drops it.
2. Capture the pane and confirm the input box holds only your text.
3. Send Enter as a separate call:
   `tmux copy-mode -q -t '=<session>:' \; send-keys -t '=<session>:' Enter`.
4. Capture again and confirm a submitted turn and an acknowledgement.

Address a pane by its exact target, `=<session>:` (for example
`-t '=tm-api:'`), never a bare session name. tmux falls back to a prefix match
when no exact session exists, so a bare target can reach the wrong session.

Keep one send under about 600 characters. Write anything longer to a brief file
and send a short pointer to its absolute path. Relay only what the user ruled;
never add an action the user did not name.
