"""How the speech check reads simple spoken and written numbers (#14217)."""
from functools import lru_cache
import re

UNITS = ("zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen "
         "sixteen seventeen eighteen nineteen").split()
TENS = "twenty thirty forty fifty sixty seventy eighty ninety".split()
ORDINALS = {"one": "first", "two": "second", "three": "third", "five": "fifth", "eight": "eighth",
            "nine": "ninth", "twelve": "twelfth"}
MONEY = {"dollar": "$", "euro": "€", "cent": "¢"}
# Large, fractional and signed numbers are outside the simple rule.
OUTSIDE = set("million billion trillion dozen half halve quarter minus negative".split())
AMOUNT = re.compile(r"([$€])(0|[1-9][0-9]{0,3})(?:\.([0-9]{2}))?")
PLAIN = re.compile(r"((?:0|[1-9][0-9]{0,3})(?:\.[0-9]+)?)(%?)")
ORDINAL = re.compile(r"([1-9][0-9]{0,3})(?:st|nd|rd|th)")
CLOCK = re.compile(r"([1-9]|1[0-2]):([0-5][0-9])")


def cardinals(n):
    """The usual spoken forms of 0 to 9999, with and without "and"."""
    if n < 20:
        return [UNITS[n]]
    if n < 100:
        return [TENS[n // 10 - 2] + (" " + UNITS[n % 10] if n % 10 else "")]
    size, name = (1000, "thousand") if n >= 1000 else (100, "hundred")
    head, rest = f"{UNITS[n // size]} {name}", n % size
    if not rest:
        return [head]
    return [f"{head} {joint}{tail}" for tail in cardinals(rest) for joint in (("", "and ") if rest < 100 else ("",))]


@lru_cache(maxsize=1)
def number_phrases():
    """Map each spoken number to its one value; no phrase has two."""
    known = {words: ("number", str(n)) for n in range(10000) for words in cardinals(n)}
    for n in range(1, 100):
        head, space, last = cardinals(n)[0].rpartition(" ")
        last = ORDINALS.get(last) or (last[:-1] + "ieth" if last.endswith("y") else last + "th")
        known[head + space + last] = ("ordinal", str(n))
    known.update({f"{UNITS[n // 100]} hundred{tail}": ("number", str(n)) for n in range(1100, 2000)
                  for tail in ([f"{joint}{cardinals(n % 100)[0]}" for joint in (" ", " and ")] if n % 100 else [""])})
    # Hours stop at 12 and year pairs start at 13, so "ten thirty" is only a time.
    for first in range(1, 21):
        for second in range(1, 60 if first < 13 else 100):
            words = f"{cardinals(first)[0]} {'oh ' if second < 10 else ''}{cardinals(second)[0]}"
            known[words] = ("time", f"{first}:{second:02}") if first < 13 else ("number", f"{first}{second:02}")
    return known, {word for words in known for word in words.split()} - {"and", "oh"}


def simple_pieces(text):
    """Split into (word or item, whether only a space follows); raise on anything unlisted."""
    known, _ = number_phrases()
    text = " ".join(text.casefold().split())
    text = re.sub(r"(?<=[^\W\d_])[’'](?=[^\W\d_])", "", text)
    text = re.sub(r"\b([ap])\.m\b\.?", r"\1m", text)
    text = re.sub(r"(?<=[0-9])(?=[ap]m\b)", " ", text)
    text = re.sub(r"(?<!\S)([1-9]|1[0-2]):00(?= [ap]m\b)", r"\1", text)
    text = re.sub(r"(?<!\S)eur (?=[0-9])", "€", text).replace("per cent", "percent")
    pieces = []
    for chunk in text.split():
        body = chunk.rstrip(".,!?;:")
        spaced = body == chunk
        if body in ("&", "+"):
            # An item never joins a spoken number: "one hundred & five" is not 105.
            pieces.append((("word", "and" if body == "&" else "plus"), spaced))
        elif clock := CLOCK.fullmatch(body):
            pieces += ([(("number", clock[1]), True), ("oclock", spaced)] if clock[2] == "00"
                       else [(("time", body), spaced)])
        elif amount := AMOUNT.fullmatch(body):
            pieces.append(((amount[1], int(amount[2] + (amount[3] or "00"))), spaced))
        elif plain := PLAIN.fullmatch(body):
            pieces.append((("percent" if plain[2] else "number", plain[1]), spaced))
        elif ordinal := ORDINAL.fullmatch(body):
            pieces.append((("ordinal", ordinal[1]), spaced))
        else:
            words = body.split("-")
            if not all(word.isalpha() for word in words):
                raise ValueError("Not a simple case")
            # "twenty-five" is one number; "five-ten" stays two and is refused.
            pieces += [(word, word in TENS and len(known.get(after, ("", ""))[1]) == 1)
                       for word, after in zip(words, words[1:])] + [(words[-1], spaced)]
    return pieces


def spoken_number(pieces, start):
    """Read the whole run of number words at `start`; return its item and end."""
    known, vocabulary = number_phrases()
    end = start + 1
    while end < len(pieces) and pieces[end - 1][1]:
        word = pieces[end][0]
        joins = word in ("oh", "point") or word == "and" and pieces[end - 1][0] in ("hundred", "thousand")
        if word not in vocabulary and not (joins and pieces[end][1] and end + 1 < len(pieces)
                                           and pieces[end + 1][0] in vocabulary):
            break
        end += 1
    whole, point, decimals = " ".join(word for word, _ in pieces[start:end]).partition(" point ")
    kind, value = known[whole]
    if point:
        digits = [UNITS.index(word) for word in decimals.split()]
        if kind != "number" or max(digits) > 9:
            raise ValueError("Not a simple decimal")
        value += "." + "".join(map(str, digits))
    return (kind, value), end


def with_unit(items, index):
    """Join a number to the percent or money words after it; return the item and its end."""
    (kind, value), spaced = items[index]
    unit = items[index + 1][0][1] if spaced and index + 1 < len(items) else None
    if kind == "number" and unit == "percent":
        return ("percent", value), index + 2
    name = unit if value == "1" else str(unit)[:-1] if str(unit).endswith("s") else None
    if kind != "number" or name not in MONEY or not value.isdecimal():
        return (kind, value), index + 1
    sign, amount, end = MONEY[name], int(value), index + 2
    if sign == "¢":
        # "100 cents" is never a dollar: only 1 to 99 cents are money here.
        return ((sign, amount), end) if 0 < amount < 100 else ((kind, value), index + 1)
    amount *= 100
    rest = end + (items[end:end + 1] == [(("word", "and"), True)])
    if amount and items[end - 1][1] and [item for item, _ in items[rest + 1:rest + 2]] in (
            [("word", "cent")], [("word", "cents")]):
        (kind, cents), spaced = items[rest]
        if kind == "number" and spaced and cents.isdecimal() and 0 < int(cents) < 100:
            return (sign, amount + int(cents)), rest + 2
    return (sign, amount), end
