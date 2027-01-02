"""Short-lived bearer tokens for the internal API."""

import base64
import json
import time

from services.auth.session import SessionStore


def issue(store: SessionStore, user_id: int, scopes):
    body = json.dumps({"sub": user_id, "scopes": sorted(scopes), "iat": int(time.time())})
    return base64.urlsafe_b64encode(body.encode()).decode()


def decode(token: str):
    raw = base64.urlsafe_b64decode(token.encode())
    return json.loads(raw)


def refresh(store: SessionStore, token: str):
    claims = decode(token)
    return issue(store, claims["sub"], claims["scopes"])
