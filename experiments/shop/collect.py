"""Collects the 1,000 products of the test shop through the deployed service, in five runs at once.
Picchio is private, so the shop in the same cloud passes the requests on.
Usage: PASSWORD=.. collect.py <shop that calls Picchio> <shop to collect from> <prefix for the IDs of the runs>"""
import sys, json, time, urllib.request, urllib.error
from concurrent.futures import ThreadPoolExecutor
service, shop, prefix = sys.argv[1].rstrip("/"), sys.argv[2].rstrip("/"), sys.argv[3]
import os
password = os.environ["PASSWORD"]
def ask(method, path, body=None):
    r = urllib.request.Request(service + "/picchio" + path, method=method, data=None if body is None else json.dumps(body).encode(),
        headers={"X-Shop-Password": password, "Content-Type": "application/json", "User-Agent": "picchio-test"})
    for i in range(5):
        try:
            with urllib.request.urlopen(r, timeout=60) as a:
                t = a.read(); return a.status, json.loads(t) if t else None
        except urllib.error.HTTPError as e:
            if e.code < 500: return e.code, e.read().decode()[:300]
            print("again after", e.code, e.read()[:200])
        except OSError as e: print("again after", e)
        time.sleep(3)
    sys.exit("the service doesn't answer")
host = shop.split("//")[1]
print("login", ask("PUT", "/login", {"website": host, "values": {"password": password}})[0])
def run(c):
    steps = [{"fill": {"into": {"label": "Name"}, "value": {"text": "picchio"}}}, {"fill": {"into": {"label": "Password"}, "value": {"secret": "shop.password"}}},
        {"click": {"button": "Sign in"}}, {"extract": {"name": "hello", "from": {"css": "h1"}}}, {"screenshot": False}, {"open": f"{shop}/category/{c}"},
        {"each": {"of": {"css": ".product"}, "fields": [{"name": "name", "from": {"css": "h2"}}, {"name": "price", "from": {"css": "b"}}], "next": {"click": {"link": "Next page"}, "times": 50}}}]
    begun = time.time(); first = None
    s = ask("PUT", f"/runs/{prefix}-{c}", {"owner": "test", "pages": [{"name": c, "url": shop + "/login", "steps": steps}]})
    if s[0] != 202: return c, s, []
    while time.time() - begun < 480:
        _, v = ask("GET", f"/runs/{prefix}-{c}")
        if first is None and v["state"] == "running": first = time.time() - begun
        if v["state"] in ("completed", "failed", "interrupted", "timed_out", "cancelled"): break
        time.sleep(3)
    took = time.time() - begun; items = []
    url = v["files"].get(f"{c}.jsonl")
    if url:
        with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "picchio-test"}), timeout=60) as a: items = [json.loads(l) for l in a]
    p = (v["report"] or {"pages": [{}]})["pages"][0]
    return c, f"{v['state']} running after {first and round(first)} s, done after {round(took)} s, sandbox {v['done'] and v['done']['sandbox']}, container {round(v['done']['times']['began']/1000-begun,1) if v['done'] else None} s, times {v['done'] and {k: x for k, x in v['done']['times'].items() if k != 'began'}}, hello {p.get('data')}, error {p.get('error') or v['error']}, secret seen {password in json.dumps(v)}", items
with ThreadPoolExecutor(5) as pool: all_ = list(pool.map(run, ["tools", "books", "toys", "food", "music"]))
names = set()
for c, s, items in all_:
    print(c, len(items), s); names |= {i["name"] for i in items}
print("products:", len(names))
