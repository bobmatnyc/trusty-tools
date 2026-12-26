"""Interactive local provisioning. No clipboard access, command-line tokens or secret output."""

import getpass
import re
import subprocess
import sys


def key(assistant):
    if not re.fullmatch("[a-z][a-z0-9-]{0,45}", assistant):
        raise ValueError("Invalid assistant ID")
    return "TA_TELEGRAM_" + assistant.upper().replace("-", "_") + "_TOKEN"


def verify_name(assistant, username):
    key(assistant)
    if assistant == "architect":
        raise ValueError("Architect is unavailable over Telegram")
    expected = "ta_" + assistant.replace("-", "_") + "_bot"
    if username.lower() != expected or len(expected) > 32:
        raise ValueError("Expected a dedicated TA bot for this assistant")


def verify_bot(me, username, assistant):
    verify_name(assistant, username)
    if (
        me.get("is_bot") is not True
        or me.get("username", "").lower() != username.lower()
        or type(me.get("id")) is not int
        or me["id"] <= 0
    ):
        raise ValueError("Wrong bot")


def main(assistant, username):
    verify_name(assistant, username)
    if not sys.stdin.isatty() or not re.fullmatch("[A-Za-z0-9_]{2,29}bot", username):
        raise SystemExit("Use Terminal with a Telegram bot username.")
    name = key(assistant)
    print(f"Trusty Assistants • {assistant} • @{username}")
    print(
        "Use a newly issued token from BotFather. Input is hidden. This only stores the key."
    )
    token = getpass.getpass("New bot token: ").strip()
    if not re.fullmatch(r"[0-9]{5,16}:[A-Za-z0-9_-]{30,100}", token):
        raise SystemExit("Invalid token format. Nothing saved.")
    result = subprocess.run(
        ["tm", "secrets", "set", name, "--value", "-"],
        input=token.encode(),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    if result.returncode:
        raise SystemExit("Vault write failed. Run tm secrets doctor.")
    print(f"Saved {name} in Trusty Secrets. Pairing is separate.")


if __name__ == "__main__":
    main(*sys.argv[1:])
