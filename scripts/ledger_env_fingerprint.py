#!/usr/bin/env python3
import sys, json, hashlib

env = json.load(sys.stdin)
vals = dict(x.split("=", 1) for x in env if "=" in x)
key = vals.get("AGHUB_LEDGER_KEY", "")
print(hashlib.sha256(key.encode()).hexdigest())
print(vals.get("AGHUB_LEDGER_KEY_FILE", ""))
print(vals.get("AGHUB_DB", ""))
