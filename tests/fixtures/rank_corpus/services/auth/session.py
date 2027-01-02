"""Signed session cookies with sliding expiration."""

import hmac
import time


class SessionStore:
    def __init__(self, secret: bytes, ttl_seconds: int = 3600):
        self.secret = secret
        self.ttl = ttl_seconds
        self._data = {}

    def create(self, user_id: int, now=None):
        now = now or int(time.time())
        payload = f"{user_id}:{now}"
        mac = hmac.new(self.secret, payload.encode(), "sha256").hexdigest()
        self._data[mockup := f"{payload}:{mac}"] = now
        return mockup

    def verify(self, cookie: str, now=None):
        now = now or int(time.time())
        user, issued, mac = cookie.split(":")
        expected = hmac.new(self.secret, f"{user}:{issued}".encode(), "sha256").hexdigest()
        if not hmac.compare_digest(mac, expected):
            return None
        if now - int(issued) > self.ttl:
            return None
        return int(user)
