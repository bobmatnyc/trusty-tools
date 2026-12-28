---
title: "Trusty Voice (Preview): Speak Instead of Typing"
slug: trusty-voice
summary: "A preview, not available yet. Trusty Voice turns your speech into text on your Mac and puts it where your cursor is. Parts for iPhone and iPad are in internal preview."
kind: feature
status: ready
author: bobmatnyc
---

**You cannot get Trusty Voice yet.** It is an early preview, and there is no public version to install. This page shows what it does today, what is in work and what is planned.

Trusty Voice lets you speak where you would normally type. On the Mac, it runs as a local preview. On iPhone and iPad, it is in internal preview, which includes talking with your assistant on your Mac.

## Dictation on the Mac

Trusty Voice sits in the menu bar. It has a small floating pane and no main window.

### What You Do

1. Put the cursor where you want the text, or select the text you want to replace.
2. Press Option-W and speak.
3. Press Option-W again to stop.

To cancel, press Esc. You can choose another shortcut in the pane.

### What Happens

Your Mac turns the speech into text with Apple's speech recognition. Trusty Voice then puts the text in once, at the cursor or over your selection. After that, it puts back what was on your clipboard before.

If you have moved to another place in the meantime, it does not insert the text. The pane offers Copy instead.

### What It Never Does

- It never presses Return and never sends a message. You read the text first and send it yourself.
- It does not put text into a field that macOS marks as a password field.
- It never saves a sound file.
- It never uses a server to turn your speech into text. That happens on your Mac.

### What It Needs

- macOS 26 or later.
- A Mac with Apple silicon.
- A language that Apple's speech recognition supports. Trusty Voice uses the language of your Mac.
- Perhaps one download by macOS, to get Apple's speech model.

### Which Permissions It Asks For

- **Microphone**, the macOS permission to listen.
- **Accessibility**, the macOS permission to find your text field and put the text in.

### What Is Not Confirmed Yet

Dictation into browsers and chat apps is not confirmed yet.

## On iPhone and iPad

These parts are built and in internal preview.

- **Dictation.** Speak, and your words become text on the device.
- **Meeting recording.** The recordings stay on the device.
- **Talking with your assistant on your Mac.** You pair the device with your Mac first. Then you speak, and you hear the answer in an Apple voice. You can interrupt an answer, but how quickly it stops on an iPhone has not been measured.

### Where Your Words Go

Your iPhone or iPad turns your speech into text itself, and the sound stays on the device. When you talk with your assistant, your words then go as text to the paired Mac. The assistant there may use an online model, so your words may also go to an online service.

## In Work

These parts are being built and tested. Some may reach the internal preview first.

- **Corrections.** If you correct yourself, the correction replaces an answer that has not started yet.
- **Transcripts with speaker labels.** The text shows which speaker said what. This needs iOS 26 or later. It has not been tested for quality with real voices.
- **"Hey Trusty".** You say these words to start. This is off by default and works only while the app is open. It has not been tested in real rooms.
- **History.** On the Mac, a list of your recent dictations. It is kept in memory only and is gone when you quit the app.
- **Sound display.** On the Mac, a new display of the sound while you speak.

## Planned

These parts are not built.

- A choice of speech engines. Apple's stays the default.
- Names for the speakers in a transcript.
- A filter for other people's voices.
- Answers that you start to hear while the rest is still being written.
