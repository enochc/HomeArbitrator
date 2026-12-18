"""Optional AWS Lambda relay for the Arbi Alexa skill.

Only needed if Alexa can't reach MeatHandler on port 443 (see README.md).
Alexa calls this function; it forwards the request unchanged to Arbitrator's
/v1/alexa through MeatHandler, with an Arbitrator client token, and hands back
Arbitrator's answer. Arbitrator still checks the skill id and the timestamp.

Runtime: Python 3.12 or later. No packages needed.
Environment variables (Lambda > Configuration > Environment variables):
  ARBITRATOR_URL    https://<your-public-host>:<port>/v1/alexa
  ARBITRATOR_TOKEN  a token from `arbitrator client add alexa-relay`
Set the function's timeout to 8 seconds.
"""

import json
import os
import urllib.error
import urllib.request


def lambda_handler(event, context):
    req = urllib.request.Request(
        os.environ["ARBITRATOR_URL"],
        data=json.dumps(event).encode(),
        headers={
            "Content-Type": "application/json",
            "Authorization": "Bearer " + os.environ["ARBITRATOR_TOKEN"],
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=7.5) as res:
            return json.loads(res.read() or b"{}")
    except (urllib.error.URLError, TimeoutError, ValueError) as e:
        print("relay failed:", e)
        return {
            "version": "1.0",
            "response": {
                "outputSpeech": {"type": "PlainText", "text": "Sorry, I can't reach the house right now."},
                "shouldEndSession": True,
            },
        }
