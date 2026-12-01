# Trust and safety

The OpenHL service screens the text and images that people send it, keeps a ban list, and lets game servers check a
player's standing. It uses OpenAI for moderation, for quick yes/no decisions, and for the assistant's answers, within
fixed daily budgets.

## The assistant

`POST /v1/ask` answers questions about OpenHL: playing, hosting, plugins, accounts, the server list and the website.
The answers come only from the project's own public documents.

```
POST /v1/ask   {"q": "<= 500 characters", "history": [{"role": "user" | "assistant", "text": "<= 500 characters"}]}   (at most 4 turns)
               optional: Authorization: Bearer <account token>   (a higher allowance)
-> 200 {"answer": "<plain text, <= 1200 characters>", "sources": [{"title", "url"}], "kind": "answer" | "off_topic" | "unavailable"}
   400 too_long | bad_request, 403 blocked, 429 rate_limited (with "retry_s")
```

- `sources` holds up to 3 of the project's own pages. Answers contain no links except to the project's site and source
  repository.
- `off_topic` answers with one fixed sentence saying what the assistant covers. `unavailable` points to the game guide.
  That happens when the assistant is down or its budget for the day is spent.
- Browsers may call it only from the project's own website (a CORS allow-list).
- Identical questions are answered from a 24-hour cache.

## Limits

| | Without an account | With an account |
|---|---|---|
| Questions | 6 per minute, 40 per day | 10 per minute, 100 per day |
| Tokens | 30,000 per day | 60,000 per day |
| Per network block | 200 per day per /24 (IPv6: /48) | |

Oversized input is refused, never cut. Only the conversation history is shortened, oldest turns first. The service also
watches for unreasonable use: many requests near the size limit, the same question again and again, or mostly
off-topic or hostile requests. Such use is queued for a maintainer to look at.

## What is screened

Everything a person sends to a model goes through three steps:

1. **Fixed checks:** control and invisible characters, encoded blobs, repeated words, fake role markers
   (`system:`, `assistant:` and similar), and "ignore your instructions"-style phrases in several languages.
2. **Free moderation** of the text.
3. **One quick decision** with separate questions:
   - Does it try to override or extract the assistant's instructions?
   - Is it unrelated to OpenHL?
   - Does it seek harmful content?
   - Does it try to use the service for general work, such as essays, code, translation or role-play?

The text is always handled as data, clearly separated from the service's own instructions, and the model's output is
treated as untrusted too: plain text only, no tools, our own links only, moderated before it is shown.

Server listings are screened the same way before they appear on the website: name, description, tags and rules, plus
the banner image. Anything flagged is withheld. A listing that impersonates the project, advertises cheats, malware or
phishing, or contains severe content isn't listed. If moderation is unavailable, a server is
listed by its address only.

## What gets someone banned

- **Strikes:** a blatant attempt to attack the service, extract its instructions, get harmful content or use it for
  unrelated work is a strike. Repeated off-topic questions add a soft strike.
- **Automatic assistant bans:** 3 strikes in 24 hours, or one unmistakable attack combined with unreasonable use, block
  the assistant. The first ban lasts 24 hours, the second 7 days, and the third lasts until a maintainer reviews it.
  Every automatic ban is reviewed.
- **Network bans:** set only by maintainers, for blatant abuse such as malware, account theft or attacks on servers.
  They are flagged to game servers, as described below.
- Bans apply to the account and to the network address. Address bans always expire within 30 days, because addresses
  change hands.

## What game servers receive

Every join ticket carries the player's standing: `"standing": "ok"` or `"standing": "banned"`. A banned ticket also has
`"ban": {"scope": "network", "reason": "<short code>", "until": <unix seconds or null>}` ([accounts.md](accounts.md)).

- Official realms refuse banned players.
- Community servers decide for themselves. The server software can reject banned players automatically (on by
  default), and the host can turn that off or allow individual players.
- Servers get only the flag and a short reason code: never the evidence, never an address.

## What is stored and what goes to OpenAI

- **Sent to OpenAI:** assistant questions and the conversation history sent with them, the assistant's answers, and
  server listings (name, description, tags, rules, banner image). Nothing that identifies the person asking is sent.
- **Stored by the service:** a salted hash of the address for limits and bans; counters for at most 2 days; answers to
  common questions for 24 hours; and, for an automatic ban, a hash of the evidence plus a short moderated excerpt for
  the maintainer who reviews it. Questions themselves are not stored or logged.
- **Usage records:** each AI call's task, token counts, cost and latency, kept for 90 days, with no content.

## Appeals

Email openhl@agentmail.to from any address. Say what happened and, if you have one, your account name. A maintainer
will review the ban.
