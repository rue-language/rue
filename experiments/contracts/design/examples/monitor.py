"""Finite input domain and independent prediction for monitor.ruex."""

from itertools import product


def inputs():
    alphabet = [0, 1, 17, 100, 101, 255]
    return [bytes(row) for n in range(4) for row in product(alphabet, repeat=n)]


def peak(data):
    def rises():
        for i in range(1, len(data)):
            a, b = data[i - 1], data[i]
            if 1 <= a < b <= 100:
                yield 100 * (b - a) // a

    return max(rises(), default=0)
