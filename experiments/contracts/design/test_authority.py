"""Mutation tests for capability checks derived from the typed program.

Run python3 -m unittest design.test_authority after building design/formal.
"""

import unittest
from copy import deepcopy

from . import bridge
from .compiler import Workspace
from .syntax import Error

# The only effects are in the untaken arm of a match, inside a loop and
# conditional. No input can witness them by executing this entry point.
LEDGER = """
module Ledger;
capability Fee { fn price(t:u64)->u64 }
capability Report { fn emit!(n:u64) }
capability Audit { fn log!(n:u64) }
capability Unused { fn rate(t:u64)->u64 }

pub fn cost(t:u64) -> u64 no_panic { return t; }
pub fn alternate(t:u64) -> u64 no_panic { return 12; }

enum State { Ready, Waiting }

fn publish!(using out:Report, using fee:Fee)->u64 no_panic {
    match State::Ready {
        State::Waiting => {
            for i in 0..2 {
                if i == 1 { out.emit!(fee.price(i)); }
            }
        }
        State::Ready => {}
    }
    return 0;
}

pub fn main!(using out:Report, using fee:Fee)->u64 no_panic {
    return publish!(using out, using fee);
}
"""


def sites(plan):
    def one(block, opcode):
        (op,) = (op for op in block if op[0] == opcode)
        return op

    publish = plan["functions"][2]
    wait = one(publish["body"], "case")[2][0][2]
    loop = one(wait, "for")[4]
    return one(loop, "if")[2]


class Authority(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.plan, cls.policy = Workspace(providers={"Fee": "cost"}).build([("ledger", LEDGER)])
        bridge.validate((cls.plan, cls.policy))

    def reject(self, plan):
        with self.assertRaises(Error):
            bridge.derive(plan)
        with self.assertRaises(Error):
            bridge.validate((plan, self.policy))

    def test_effects_are_static(self):
        self.assertEqual(
            self.plan["capabilities"],
            [
                ["Fee", "query", "cost"],
                ["Report", "output", None],
                ["Audit", "output", None],
                ["Unused", "query", None],
            ],
        )
        query, output = sites(self.plan)
        self.assertEqual((query[0], query[2], query[4]), ("call", "cost", "Fee"))
        self.assertEqual(output, ["out", query[1], "Report"])
        self.assertEqual(self.policy["functions"][2]["outputs"], ["Fee", "Report"])
        (trace,) = bridge.model(self.plan, [b""])
        self.assertEqual((trace["result"], trace["output"]), (0, []))

    def test_dead_effects_still_need_authority(self):
        for instruction, field, value in (
            (0, 2, "alternate"),  # public, same type, wrong link
            (0, 4, "Report"),  # output cannot answer a query
            (0, 4, "Unused"),  # no provider
            (1, 2, "Fee"),  # query cannot print
            (1, 2, "Audit"),  # declared but not granted
            (1, 2, "Missing"),
        ):
            with self.subTest(instruction=instruction, field=field, value=value):
                plan = deepcopy(self.plan)
                sites(plan)[instruction][field] = value
                self.reject(plan)
        plan = deepcopy(self.plan)
        sites(plan)[1].pop()  # unlabelled output
        self.reject(plan)

    def test_grants_and_providers(self):
        for fn, field, value in (
            (0, "public", False),  # provider must be exported even in the same module
            (0, "using", ["Fee"]),  # provider must be pure
            (0, "no_panic", False),  # no_panic service call
            (2, "module", "Hidden"),  # private call across modules
            (2, "using", ["Report"]),  # query without grant
            (2, "using", ["Fee"]),  # write without grant
            (3, "using", ["Report"]),  # call without all delegated grants
            (3, "using", ["Report", "Fee", "Fee"]),
            (3, "using", ["Report", "Fee", "Missing"]),
        ):
            with self.subTest(fn=fn, field=field, value=value):
                plan = deepcopy(self.plan)
                plan["functions"][fn][field] = value
                self.reject(plan)
        plan = deepcopy(self.plan)
        plan["functions"][0]["params"][0][0] = "borrow"
        self.reject(plan)

    def test_declarations(self):
        for index, decl in (
            (0, ["Fee", "query", None]),
            (0, ["Fee", "query", "alternate"]),
            (1, ["Report", "output", "cost"]),
            (2, ["Report", "output", None]),  # duplicate name even if one declaration is unused
            (2, ["Audit", "other", None]),
            (3, ["Unused", "query", "missing"]),  # even an unused link must resolve
        ):
            with self.subTest(index=index, decl=decl):
                plan = deepcopy(self.plan)
                plan["capabilities"][index] = decl
                self.reject(plan)
        plan = deepcopy(self.plan)
        del plan["capabilities"]
        self.reject(plan)
        plan = deepcopy(self.plan)
        plan["entry"] = "publish"
        plan["functions"][2]["public"] = True
        self.reject(plan)

    def test_stale_graph(self):
        # A direct invocation of this public pure function is legal, but the
        # old report still claims the Fee query. The combined check must fail.
        plan = deepcopy(self.plan)
        sites(plan)[0].pop()
        bridge.derive(plan)
        with self.assertRaises(Error):
            bridge.validate((plan, self.policy))
        # Swapping a callee's grant order changes the call record reconstructed
        # at its caller even though the set of authorized effects is the same.
        plan = deepcopy(self.plan)
        plan["functions"][2]["using"].reverse()
        bridge.derive(plan)
        with self.assertRaises(Error):
            bridge.validate((plan, self.policy))
        # All these edits leave an internally consistent detached graph.
        for fn, field, value in (
            (2, "outputs", []),
            (2, "calls", []),
            (2, "calls", [["alternate", []]]),
            (3, "calls", []),
            (3, "no_panic", False),
        ):
            with self.subTest(fn=fn, field=field):
                policy = deepcopy(self.policy)
                policy["functions"][fn][field] = value
                (reply,) = bridge.request("policy", [policy])
                self.assertTrue(reply["ok"])
                with self.assertRaises(Error):
                    bridge.validate((self.plan, policy))
