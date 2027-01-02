# Part of guard.sh (#14516): asks Codex whether the chat of this event is pinned now, in the same
# stay as when the event was sent: its sectionEnteredAt must be the `pinned` time in the header.
# One line on stdout: ALLOW, or REFUSE and the reason. Each decision goes to pin-hook.log here; the
# sender reads it to learn of a refusal, so a decision that cannot be written there never allows.
import json, os, re, signal, subprocess, sys, time
CODEX = '/opt/homebrew/bin/codex'
HERE = os.path.dirname(os.path.abspath(__file__))
HEAD = re.compile(r'\[Architect event ([0-9a-f]{12}-[0-9]+) \| pinned ([0-9]{1,12})(?: \| task [^]|\n]+)?\]')
d, p = {}, None


def end(word, why=''):
    signal.alarm(0)
    if p:
        p.kill()
    prompt = str(d.get('prompt'))
    head = HEAD.match(prompt)
    event = head.group(1) if head else (re.findall(r'[0-9a-f]{12}-[0-9]+', prompt[:60]) or [None])[0]
    row = {'t': round(time.time(), 4), 'verdict': word, 'why': why, 'chat': d.get('session_id'),
           'event': event, **seen}
    try:
        with open(HERE + '/pin-hook.log', 'a') as f:
            f.write(json.dumps(row) + '\n')
    except (OSError, ValueError) as e:
        # #14516: unlogged, a refusal never reaches the sender and a pass is not on record.
        word = 'REFUSE'
        why = (why + '; ' if why else '') + 'not written to pin-hook.log (' + type(e).__name__ + '), so the Architect does not learn of it'
    print((word + ' ' + why).strip(), flush=True)
    os._exit(0)


def ask(n, method, params):
    p.stdin.write(json.dumps({'id': n, 'method': method, 'params': params}) + '\n')
    p.stdin.flush()
    while True:
        r = json.loads(p.stdout.readline())
        if r.get('id') == n and 'method' not in r:
            return r['result']


seen = {}
signal.signal(signal.SIGALRM, lambda *_: end('REFUSE', 'Codex did not answer in time'))
signal.alarm(5)
try:
    d = json.load(sys.stdin)
    chat = d['session_id']
    head = HEAD.match(str(d.get('prompt')))
    if not head:
        end('REFUSE', 'the event names no pin time')
    seen['pinned'] = int(head.group(2))
    p = subprocess.Popen([CODEX, 'app-server', '--disable', 'daemon_auto_start'], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    ask(1, 'initialize', {'clientInfo': {'name': 'architect-pin-hook', 'version': '1'}})
    p.stdin.write('{"method":"initialized"}\n')
    s = ask(2, 'threadSection/list', {})
    pinned = [x['id'] for x in s['data'] if x['name'] == 'Pinned']
    if len(pinned) != 1 or s.get('nextCursor'):
        end('REFUSE', 'Codex has no single section Pinned')
    seen['asked'] = time.time()
    rows = ask(3, 'thread/list', {'includedThreadIds': [chat], 'sectionId': pinned[0], 'archived': False})['data']
    seen['answered'] = time.time()
    if len(rows) != 1 or rows[0]['id'] != chat or rows[0]['section']['id'] != pinned[0]:
        end('REFUSE', 'this chat is not pinned')
    at = rows[0].get('sectionEnteredAt')
    seen['entered'] = at
    # #14516: an unpin and repin since the send gives a new time; a missing one proves nothing.
    if type(at) is int and at == seen['pinned']:
        end('ALLOW')
    end('REFUSE', 'the pin of this chat is not the one the event was sent under')
except Exception as e:
    end('REFUSE', 'no clear answer from Codex: ' + type(e).__name__)
