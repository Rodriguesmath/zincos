"""Password hashing helpers."""

import hashlib
import os

ITERATIONS = 210_000


def derive(password: str, salt: bytes = b"", iterations: int = ITERATIONS) -> bytes:
    return hashlib.pbkdf2_hmac("sha256", password.encode(), salt, iterations)


def new_salt() -> bytes:
    return os.urandom(16)


def verify(password: str, salt: bytes, expected: bytes) -> bool:
    return derive(password, salt) == expected
