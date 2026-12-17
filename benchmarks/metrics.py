"""Strict, per-scenario developer benchmark gates. No third-party packages."""

from math import ceil, isfinite
from statistics import median


def _finite(value):
    return type(value) in (int, float) and isfinite(value)


def summarize(rows):
    """Return sample count, median and nearest-rank p95, excluding sample zero."""
    seen = set()
    warm = []
    for number, duration in rows:
        if type(number) is not int or number < 0 or number in seen:
            raise ValueError("sample numbers must be unique, nonnegative integers")
        if not _finite(duration) or duration < 0:
            raise ValueError("invalid measured duration")
        seen.add(number)
        if number:
            warm.append(duration)
    if len(warm) < 21:
        raise ValueError("at least 21 timed samples are required per scenario")
    warm.sort()
    return len(warm), median(warm), warm[ceil(.95 * len(warm)) - 1]


def passes(method_ms, file_regression, precision):
    """Missing or undefined measurements leave the gate open."""
    return (
        all(map(_finite, (method_ms, file_regression, precision)))
        and 0 <= method_ms < 250
        and -1 <= file_regression < .10
        and .95 < precision <= 1
    )
