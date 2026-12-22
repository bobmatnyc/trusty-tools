# Telegram channel for Trusty Assistants

This isolated prototype uses the existing trusty-channels Telegram client and the TA chat service. Each assistant has a distinct bot, vault key, private chat, cursor and active TA thread. A worker handles one bot. The shared local database enforces unique bot and assistant bindings. No bot gets the Mac owner token. No shared tm bot is used.

## Local setup

Create one dedicated bot in BotFather. Keep it private and disable group joins. Use only a newly issued credential. For example, run `python3 setup_bot.py home-assistant your_home_bot`. The Terminal prompt hides input and feeds tm secrets set on stdin. Rotate any disclosed credential with BotFather first.

Use Python 3.12 with faster-whisper 1.2.1, cached small.en weights, FFmpeg with libopus and macOS say. Build the transport from this directory with `cargo build --release` in a complete checkout. Run `python3 -m unittest test_channel` with Node installed for local fixtures.

## Pair and run after review

Verify that the intended assistant appears in TA chat, the shared notification policy permits this channel, and no other listener uses the bot. A dedicated token comes from the project vault. From this directory in the approved environment run

```sh
tm secrets exec --stdin TA_TELEGRAM_IZZIE_TOKEN -- python3 run.py izzie ta_izzie_bot --pair
```

Open the one-time link in your own Telegram account and confirm the numeric ID on the Mac. Pairing expires in five minutes. Repeat the command without --pair to run. Supply --link with the trusted HTTPS TA chat base URL for Open in TA. This opens the web thread and cannot submit an action. Never expose the loopback chat server publicly. Use /new for a new thread and /silent or /normal to change notification sound.

## Boundaries

The poller reads only messages and button callbacks from the paired private chat. Telegram cloud chats are not end-to-end encrypted. Text replies, voice notes and simple decision questions leave the Mac. Do not enable confidential channels without content policy review. Voice is English, up to two minutes. Review the transcript before submitting. Long spoken replies are limited to the first 900 characters. Temporary audio is removed after processing.

Only stored TA requests with a single exact Approve or Decline choice get those buttons. They submit a form answer, never a privileged approval. Mac presence checks stay local. Other requests get a generic alert. Snooze checks the original request is still open after one hour. The local SQLite database holds routing IDs and pending card data including unconfirmed transcripts for up to 15 minutes while running. Polling claims updates before effects, so an interrupted request may require manual reconciliation. Never automatically retry an uncertain send.

Production work remains for the shared notification dispatcher, review of delivery policy, installation, real pairing and a controlled delivery check. Do not use live Telegram for the test suite.
