# Alexa: "Alexa, tell Arbi to ..."

A private custom Alexa skill that hands whatever you say after "tell Arbi to"
to Arbitrator's voice pipeline, then speaks the reply:

> "Alexa, tell Arbi to turn on the loft lights." "Turning on Loft lights."

The skill stays in the Development stage. That is free, needs no Amazon
review, and works on every Echo signed in to the same Amazon account as the
developer account. Nobody else can find or use it.

## How it fits together

```
Echo -> Amazon -> AWS Lambda relay -> https://<public-host>:<port>/v1/alexa -> MeatHandler TLS -> Arbitrator /v1/alexa -> voice pipeline
```

Alexa only calls HTTPS URLs on port 443, and MeatHandler's public port isn't
443. So a small AWS Lambda function (`lambda_relay.py`) sits in between: Alexa
calls the function, and the function forwards the request to MeatHandler's
existing public port with an Arbitrator client token.

Arbitrator's `POST /v1/alexa` (crates/arbitrator-server/src/alexa/):

- Accepts a request only with an Arbitrator client token (the relay) or
  Amazon's own signature (if Alexa ever calls it directly on 443).
- Checks that the request is for your skill id and is no more than 150 seconds old.
- Runs the words through the same pipeline as `/v1/voice`, so names, aliases,
  rooms, facts and the command log all work the same.
- Answers "Working on it" if the command takes longer than about 6.5 s (Alexa
  gives up at 8 s). The command still finishes.

MeatHandler already passes `/v1/*` through to Arbitrator, so no new route or
port is needed there.

### Why not forward port 443 on the router?

It would skip AWS, and Arbitrator can check Amazon's signature on its own.
But many home routers, Linksys mesh routers among them, serve their own admin
page on 443. Forwarding 443 to the Pi then cuts you off from the router's
admin page. That happened here, so the Lambda relay is the setup to use. Only
forward 443 if you know your router's admin page is on another port.

### What the relay costs

AWS Lambda's free tier covers a million calls a month, far more than a house
will use, so this should cost nothing. Creating an AWS account asks for a
card. Each command picks up a few hundred milliseconds, more on the first
call after a quiet spell while the function starts.

### The certificate

The relay calls `https://<public-host>:<port>`, so it must trust MeatHandler's
public certificate (`MH_PUBLIC_CERT`, served to clients that ask for
`MH_PUBLIC_HOST`). A certificate from a public CA (Let's Encrypt, DigiCert,
Sectigo and so on) just works. If it is from your own CA, paste that CA's
certificate into the relay's `ARBITRATOR_CA_PEM` setting (step 5).

## Setup

Order matters a little: the Lambda trigger needs the skill id, and the skill
needs the Lambda's ARN, so create the skill first, then the function, then
point the skill at the function.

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
`ARB_ALEXA_SKILL_ID`, `/v1/alexa` answers 404. MeatHandler needs
`MH_ARBITRATOR_URL` set, which it already has.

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

### 4. A token for the relay

From the Mac, in `~/HomeArbitrator`:

```
scripts/arbitrator-deploy.sh --token alexa-relay
```

or on the Pi: `arbitrator client add alexa-relay`. The token is shown once;
keep it for step 5. To cut the relay off later: `arbitrator client revoke alexa-relay`.

### 5. The Lambda function

1. Sign in to the AWS console (console.aws.amazon.com). Any AWS account works;
   it doesn't have to match the Amazon account your Echos use.
2. Pick the region in the top right **before** creating anything: **US East
   (N. Virginia)** for English (US). Alexa only calls Lambda in a few regions,
   and that one is always allowed.
3. Open **Lambda > Create function**. Choose **Author from scratch**. Name:
   `arbi-relay`. Runtime: **Python 3.12** or later. Architecture: either.
   Leave the execution role on "Create a new role with basic Lambda
   permissions". Click **Create function**.
4. In the **Code** tab, replace the contents of `lambda_function.py` with
   `lambda_relay.py` from this folder. Click **Deploy**.
5. **Configuration > General configuration > Edit**: set Timeout to **8 sec**.
   Memory can stay at 128 MB. Save.
6. **Configuration > Environment variables > Edit**, add:
   - `ARBITRATOR_URL` = `https://<public-host>:<port>/v1/alexa`, MeatHandler's
     public hostname and port, the same ones the phone app uses.
   - `ARBITRATOR_TOKEN` = the token from step 4.
   - `ARBITRATOR_CA_PEM` (only if MeatHandler's public certificate is from
     your own CA) = that CA certificate's PEM text.
   Save.
7. **Add trigger** (in the function overview): choose **Alexa** (Alexa Skills
   Kit). Keep **Skill ID verification** on and paste your skill id. Add.
8. Copy the function's **ARN** from the top of the page
   (`arn:aws:lambda:us-east-1:...:function:arbi-relay`).

Quick check before wiring Alexa: in the **Test** tab, make a test event
named `ping` with `{}` as its body and click **Test**. Arbitrator answers 400
to an empty request, so the result is "Sorry, I can't reach the house right
now" and the log shows `relay failed: HTTP Error 400`. A 400 means the relay
reached Arbitrator; a timeout or certificate error means it didn't.

### 6. Point the skill at the function

In the Alexa console, open **Build > Endpoint**, choose **AWS Lambda ARN**,
paste the ARN into **Default Region**, and click **Save Endpoints**.

### 7. Test

1. In the console's **Test** tab, set "Skill testing is enabled in" to
   **Development**.
2. Type `tell arbi to turn on the loft lights`. The JSON output pane shows the
   request and Arbitrator's reply. If something is off, check the relay's log
   (Lambda > Monitor > View CloudWatch logs) and Arbitrator's
   (`journalctl -u arbitrator -f`), which logs why it refused a request.
3. Say it to an Echo. Development skills are enabled on your account's
   devices automatically.

Things to try: "Alexa, open Arbi" (it asks what to do, then listens),
"Alexa, ask Arbi is the porch light on", "Alexa, tell Arbi to remember that the
wifi password is on the fridge".

## Troubleshooting

- **Alexa says "Sorry, I can't reach the house right now."** The relay
  couldn't get an answer. Its CloudWatch log shows `relay failed:` and why:
  - `HTTP Error 401`: the token is wrong or revoked. Make a new one (step 4).
  - `HTTP Error 400`: Arbitrator refused the request. `journalctl -u arbitrator`
    shows `alexa: refused a request: ...` (wrong skill id, or the Pi's clock is
    off and the timestamp is too far from now).
  - `HTTP Error 404`: `ARB_ALEXA_SKILL_ID` isn't set, or Arbitrator wasn't restarted.
  - `CERTIFICATE_VERIFY_FAILED`: the relay doesn't trust MeatHandler's
    certificate. Set `ARBITRATOR_CA_PEM` (step 5).
  - A timeout: the URL or port is wrong, or the router's forward for
    MeatHandler's public port is missing. Check that
    `https://<public-host>:<port>/v1/health` answers `ok` from a phone on
    mobile data.
- **Alexa says "There was a problem with the requested skill's response."**
  The function itself failed or timed out. Check its timeout is 8 seconds and
  its log for a Python error (a missing environment variable, for example).
- **It works in the console but an Echo says it doesn't know the skill.** The
  Echo is signed in to a different Amazon account than the developer console.

## Calling Arbitrator directly instead

If you ever have port 443 free on the router, Alexa can call Arbitrator
without the relay: forward external TCP 443 to MeatHandler's HTTPS port, then
in **Endpoint** choose **HTTPS** with `https://<public-host>/v1/alexa` and the
certificate type that matches MeatHandler's public certificate ("trusted
certificate authority", or upload it if it is self-signed). Arbitrator then
checks Amazon's signature itself. Check first that the router's own admin
page isn't on 443.
