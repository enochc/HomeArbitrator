# Alexa: "Alexa, tell Arbi to ..."

A private custom Alexa skill that hands whatever you say after "tell Arbi to"
to Arbitrator's voice pipeline, then speaks the reply:

> "Alexa, tell Arbi to turn on the loft lights." "Turning on Loft lights."

The skill stays in the Development stage. That is free, needs no Amazon
review, and works on every Echo signed in to the same Amazon account as the
developer account. Nobody else can find or use it.

## How it fits together

```
Echo -> Amazon -> https://<public-host>/v1/alexa -> MeatHandler TLS -> Arbitrator /v1/alexa -> voice pipeline
```

Arbitrator's `POST /v1/alexa` (crates/arbitrator-server/src/alexa/):

- Accepts a request only if it carries Amazon's signature (`Signature-256`,
  checked against Amazon's certificate chain) or an Arbitrator client token
  (used only by the optional Lambda relay below).
- Checks that the request is for your skill id and is no more than 150 seconds old.
- Runs the words through the same pipeline as `/v1/voice`, so names, aliases,
  rooms, facts and the command log all work the same.
- Answers "Working on it" if the command takes longer than about 6.5 s (Alexa
  gives up at 8 s). The command still finishes.

MeatHandler passes `/v1/*` through to Arbitrator, including Alexa's signature
headers, so no new route is needed there.

## The port 443 problem

Alexa calls only HTTPS URLs on port 443. MeatHandler's public port isn't 443.
Two ways around it:

| | Router forward (recommended) | AWS Lambda relay |
|---|---|---|
| What you do | Forward external TCP 443 to the Pi's MeatHandler HTTPS port, next to the forward you already have | Create a small Lambda function that relays requests to MeatHandler's existing public port |
| Accounts | None beyond the Alexa developer account | An AWS account (free tier covers this) |
| Code | None | `lambda_relay.py` in this folder, pasted into the Lambda console |
| How requests are checked | Arbitrator checks Amazon's signature itself | Lambda's skill id check, then Arbitrator checks a client token, the skill id and the timestamp |
| Cost per command | Nothing extra | A Lambda call, plus a little latency |
| Downside | Port 443 is scanned more than odd ports. Every request that isn't signed by Amazon gets a 400, and the rest of MeatHandler keeps its own auth, as on today's port | One more thing to keep running, and a token stored in AWS |

**Recommendation: the router forward.** It is one rule on the router, keeps
everything on the Pi in Rust, and Amazon's signature is checked end to end.
Use the Lambda relay only if the router can't map external 443 to a different
internal port, or your ISP blocks inbound 443.

### The certificate

Alexa must trust the certificate it sees on the public hostname. MeatHandler
serves its public certificate (`MH_PUBLIC_CERT`) to clients that ask for
`MH_PUBLIC_HOST`. When you set the endpoint below, pick:

- "My development endpoint has a certificate from a trusted certificate
  authority" if that certificate comes from a public CA (Let's Encrypt,
  DigiCert, Sectigo and so on). This is the usual case.
- "I will upload a self-signed certificate in X.509 format" only if it is
  self-signed. That option is allowed for skills in development.

## Setup

### 1. Arbitrator

Add to `/etc/arbitrator/env` on the Pi (not in the repo):

```
ARB_ALEXA_SKILL_ID=amzn1.ask.skill.<the id from step 2>
```

Optional:

```
# Which room each Echo is in, so "turn on the lights" means that room's.
# Separate pairs with semicolons. Arbitrator logs the id of any Echo not listed
# ("alexa: request from an Echo with no room"), so you can copy them from the log.
ARB_ALEXA_ROOMS=amzn1.ask.device.<id>=Loft; amzn1.ask.device.<id>=Office
# Milliseconds to wait before saying "Working on it". Default 6500.
#ARB_ALEXA_DEADLINE_MS=6500
```

Restart Arbitrator (`sudo systemctl restart arbitrator`). Without
`ARB_ALEXA_SKILL_ID`, `/v1/alexa` answers 404. MeatHandler needs the new build
that passes the signature headers through (meatpi PR) and `MH_ARBITRATOR_URL`
set, which it already has.

### 2. Create the skill

1. Go to the Alexa Developer Console (developer.amazon.com/alexa/console/ask)
   and sign in with the **same Amazon account your Echos use**.
2. **Create Skill.** Name: `Arbi`. Locale: English (US), or whichever locale
   your Echos use. Experience: Other. Model: **Custom**. Hosting: **Provision
   your own**. Template: **Start from Scratch**.
3. Copy the skill id (it starts `amzn1.ask.skill.`) from the skill list or the
   Endpoint page, and put it in `ARB_ALEXA_SKILL_ID` (step 1).

### 3. Interaction model

1. In the Build tab, open **Interaction Model > JSON Editor**.
2. Replace everything with the contents of `interaction-model.json` in this
   folder. Click **Save**, then **Build skill**.

The invocation name is `arbi`. If the build refuses it (Amazon sometimes
rejects one-word names), change `invocationName` to `house arbi`, build again,
and say "Alexa, tell house arbi to ...".

Why so many intents: Alexa won't pass free text on its own. A free-text slot
(`AMAZON.SearchQuery`) needs at least one fixed word in front of it, so there
is one intent per leading word (`Say_turn` is "turn {rest}", `Say_whats` is
"what's {rest}") and Arbitrator puts the word back. If a phrase you use starts
with a word that isn't listed, add an intent named `Say_<word>` with the
sample `<word> {rest}` and rebuild; no Arbitrator change is needed. Use
underscores for spaces (`Say_good_night`). Words with apostrophes are
`Say_whats`, `Say_wheres`, `Say_whos`, `Say_hows` and `Say_dont`.

### 4. Endpoint

**With the router forward:**

1. On the router, forward external TCP 443 to the Pi's MeatHandler HTTPS port.
2. In the console, open **Endpoint**, choose **HTTPS**, and set Default Region
   to `https://<public-host>/v1/alexa` (no port, so 443).
3. Pick the certificate type (see "The certificate" above) and **Save Endpoints**.

**With the Lambda relay instead:**

1. On the Pi: `arbitrator client add alexa-relay` and keep the token.
2. In the AWS console, create a Lambda function: Author from scratch, runtime
   Python 3.12 or later, region US East (N. Virginia) for English (US).
3. Paste `lambda_relay.py` into the code editor and Deploy. Under
   Configuration, set the timeout to 8 seconds and add environment variables
   `ARBITRATOR_URL=https://<public-host>:<port>/v1/alexa` and
   `ARBITRATOR_TOKEN=<the token>`.
4. Add a trigger: **Alexa Skills Kit**, with skill id verification on and your
   skill id.
5. In the Alexa console's **Endpoint**, choose **AWS Lambda ARN** and paste the
   function's ARN. Save Endpoints.

### 5. Test

1. In the console's **Test** tab, set "Skill testing is enabled in" to
   **Development**.
2. Type `tell arbi to turn on the loft lights`. The JSON output pane shows the
   request and Arbitrator's reply. If the reply is empty, check Arbitrator's log
   (`journalctl -u arbitrator -f`): a refused request is logged with the reason.
3. Say it to an Echo. Development skills are enabled on your account's
   devices automatically.

Things to try: "Alexa, open Arbi" (it asks what to do, then listens),
"Alexa, ask Arbi is the porch light on", "Alexa, tell Arbi to remember that the
wifi password is on the fridge".

## Troubleshooting

- **Alexa: "There was a problem with the requested skill's response."**
  Arbitrator answered with an error or not at all. `journalctl -u arbitrator`
  shows `alexa: refused a request: ...` with the reason (wrong skill id,
  certificate, signature, or clock). Check the Pi's clock if it says the
  timestamp is too far from now.
- **The console says it can't reach the endpoint.** Check the port forward and
  that `https://<public-host>/v1/health` answers `ok` from outside your network
  (a phone on mobile data).
- **It works in the console but an Echo says it doesn't know the skill.** The
  Echo is signed in to a different Amazon account than the developer console.
