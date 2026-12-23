# Telegram channel for Trusty Assistants

This isolated prototype uses the existing trusty-channels Telegram client and the TA chat service. Each assistant has a distinct bot, vault key, private chat, cursor and active TA thread. A worker handles one bot. The shared local database enforces unique bot and assistant bindings. No bot gets the Mac owner token. No shared tm bot is used.

## Local setup

Create one dedicated bot in BotFather. Keep it private and disable group joins. Use only a newly issued credential. For example, run `python3 setup_bot.py home-assistant ta_home_assistant_bot`. The Terminal prompt hides input and feeds tm secrets set on stdin. Rotate any disclosed credential with BotFather first.

For text use Python 3.12. For optional transcription use faster-whisper 1.2.1, cached small.en weights, FFmpeg with libopus and macOS say. Build the transport from this directory with `cargo build --release` in a complete checkout. Use the same CARGO_TARGET_DIR when launching the worker. Without the local transcription dependencies, send text instead. Run `python3 -m unittest test_channel` with Node installed for local fixtures.

## Pair and run after review

Verify that the intended assistant appears in TA chat, the shared notification policy permits this channel, and no other listener uses the bot. A dedicated token comes from the project vault. From this directory in the approved environment run

```sh
tm secrets exec --stdin TA_TELEGRAM_IZZIE_TOKEN -- python3 run.py izzie ta_izzie_bot --pair
```

Open the one-time link in your own Telegram account and confirm the numeric ID on the Mac. Pairing expires in five minutes. Repeat the command without --pair to run. Supply --link with the trusted HTTPS TA chat base URL for Open in TA. This opens the web thread and cannot submit an action. Never expose the loopback chat server publicly. Use /new for a new thread and /silent or /normal to change notification sound.

## Boundaries

The poller reads only messages and button callbacks from the paired private chat. Telegram cloud chats are not end-to-end encrypted. Text replies and voice notes leave the Mac. Do not enable confidential channels without content policy review. Voice is English, up to two minutes. Review the transcript before submitting. Long spoken replies are limited to the first 900 characters. Temporary audio is removed after processing.

Owner alerts and decisions remain exclusively in the existing Trusty notification system. The assistant worker cannot submit decision cards. A transcript submission with an uncertain outcome stays locked until expiry. Check TA before retrying. Reply routing retains the latest 500 replies per bot. Use a dedicated ta_<assistant>_bot username with hyphens replaced by underscores. A polling conflict stops the worker. Resolve the competing listener before restarting. Do not use live Telegram for the test suite.

## Live text activity

Each private text turn shows the native typing sign and, from the first real
model start, one temporary Telegram draft. The draft reads "Thinking…" while a
model call runs, the tool's approved label while a tool runs, and "Thinking…"
again on the next model call. A step's seconds show only while that step runs.
The draft and the typing sign share one budget of one Bot API call per second.
Typing is sent again every 4.5 seconds, and an unchanged draft every 20 seconds,
under Telegram's 5 second and 30 second limits. Drafts work in private chats
only. Telegram has no call that removes a draft, so a failed turn ends it at
once with its one failure message. Status calls have a 900 ms deadline in the
Rust transport. Update that binary with the Python worker. The previous binary
cannot send previews.

The chat stream opts in with X-TA-Progress: 1. As in the Mac client, inference
and tool events use state running, done or failed. Only approved display names
appear. A keepalive or dispatch never counts as a model call. No message text,
arguments, output or model reasoning enters the preview.

Run python3 -B -m unittest test_activity for the isolated draft and stream tests.
