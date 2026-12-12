"""Compare native Rue billing with a decimal model over its declared domain."""
from decimal import Decimal, ROUND_HALF_UP
from pathlib import Path
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from ruex import Compiler, review
from verify import evaluate

MAX_PRICE = 2500
MAX_QUANTITY = 99
PERCENT_PAYABLE = Decimal("0.85")
MUTANTS = ("late_discount", "wrong_rate", "round_tie_down")


def modeled_total(unit_cents, quantity):
    gross_cents = unit_cents * quantity
    if quantity < 10:
        return gross_cents
    net_cents = Decimal(gross_cents) * PERCENT_PAYABLE
    return int(net_cents.to_integral_value(rounding=ROUND_HALF_UP))


def main():
    expected = [modeled_total(price, quantity)
                for price in range(MAX_PRICE + 1)
                for quantity in range(MAX_QUANTITY + 1)]
    with tempfile.TemporaryDirectory(prefix="rue-billing-") as work:
        compiler = Compiler(work)
        baseline = compiler.interface(HERE / "line_total.ruex")
        expected_interface = {
            "function": "line_total",
            "requires": [[0, MAX_PRICE], [0, MAX_QUANTITY]],
            "ensures": [0, 247500],
            "no_panic": True,
        }
        if baseline["line_total"] != expected_interface:
            raise RuntimeError("the declared interface disagrees with the billing contract")

        schema, model = evaluate(compiler, HERE / "expected.ruex", "line_total")
        if schema != expected_interface or list(model) != expected:
            raise RuntimeError("the Rue specification disagrees with the independent Decimal model")

        for name in ("line_total", *MUTANTS):
            source = HERE / f"{name}.ruex"
            candidate = compiler.interface(source)
            if list(review(baseline, candidate)) or candidate != baseline:
                raise RuntimeError(f"{name} changed the declared interface")
            _, actual = evaluate(compiler, source, "line_total", schema)
            if len(actual) != len(expected):
                raise RuntimeError(f"{name} returned {len(actual)} values, expected {len(expected)}")

            mismatches = [i for i, (want, got) in enumerate(zip(expected, actual)) if want != got]
            print(f"{name} | checked no_panic and bounds | clean interface diff | "
                  f"{len(mismatches):,}/{len(expected):,} native/model mismatches")
            if mismatches:
                first = mismatches[0]
                price, quantity = divmod(first, MAX_QUANTITY + 1)
                print(f"  First mismatch at unit price {price} and quantity {quantity}. "
                      f"Expected {expected[first]} cents, got {actual[first]} cents.")
            if bool(mismatches) != (name in MUTANTS):
                raise RuntimeError(f"unexpected mutation-test result for {name}")

    print("Behavior evidence comes from enumerating the declared input domain on x64.")
    print("The checker establishes the declared intervals and modeled arithmetic safety.")


if __name__ == "__main__":
    main()
