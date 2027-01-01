"""One slice of account traffic against a booted `autumn generate auth User` app.

usage: drive.py <base url> <mail dir> <accounts in the fixture> <label>

Only HTTP. The tokens come from the mails that the app writes
(`[mail] transport = "file"`). Prints each status count, and a hash of every
status in order. Needs the standard library only.
"""
import collections
import glob
import hashlib
import http.cookiejar
import os
import random
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

BASE, MAIL, ACCOUNTS, LABEL = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
PASSWORD = "river-lantern-cobalt-47"
DOMAINS = ["example.com", "mail.example.org", "corp.example.net"]
SIGNUPS, LOGINS, PAGES, FORGOT, CHANGES = 200, 400, 4000, 60, 20

rng = random.Random(7)
log = []


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def browser():
    jar = http.cookiejar.CookieJar()
    return urllib.request.build_opener(NoRedirect, urllib.request.HTTPCookieProcessor(jar))


def call(step, client, path, form=None):
    data = None if form is None else urllib.parse.urlencode(form).encode()
    try:
        with client.open(urllib.request.Request(BASE + path, data=data), timeout=120) as r:
            status, body = r.status, r.read()
    except urllib.error.HTTPError as e:
        status, body = e.code, e.read()
    assert status < 500 or status == 503, (step, path, status, body[:500])
    log.append((step, status))
    return status


def mailed(marker):
    for path in glob.glob(os.path.join(MAIL, "*")):
        with open(path, encoding="utf-8") as f:
            found = re.search(re.escape(marker) + r"([0-9a-zA-Z]+)", f.read())
        os.remove(path)
        if found:
            return found.group(1)
    raise SystemExit(f"no mail with {marker}")


def clear_mail():
    for path in glob.glob(os.path.join(MAIL, "*")):
        os.remove(path)


clear_mail()

# Sign up, then open the mailed link. 5% never do. One link in five is opened
# twice: a mail scanner, or a second click.
for n in range(SIGNUPS):
    client = browser()
    email = f"{LABEL}{n}@example.com"
    call("sign up", client, "/signup", {"email": email, "password": PASSWORD})
    token = mailed("/auth/confirm/")
    if n % 20 == 0:
        continue
    call("confirm email", client, f"/auth/confirm/{token}")
    if n % 5 == 1:
        call("confirm email, used link", browser(), f"/auth/confirm/{token}")

# Accounts of the fixture sign in. One login in ten has a wrong password.
signed_in = []
picks = rng.sample(range(1, ACCOUNTS + 1), LOGINS + FORGOT)
for n, user in enumerate(picks[:LOGINS]):
    client = browser()
    email = f"user{user}@{DOMAINS[user % 3]}"
    password = "wrong-password" if n % 10 == 0 else PASSWORD
    if call("sign in", client, "/login", {"email": email, "password": password}) == 303 and n % 10:
        signed_in.append((client, user))

for n in range(PAGES):
    call("open account page", rng.choice(signed_in)[0], "/account")

# Forgot the password. Three in four use the link.
for n, user in enumerate(picks[LOGINS:]):
    client = browser()
    clear_mail()
    call("forgot password", client, "/forgot-password", {"email": f"user{user}@{DOMAINS[user % 3]}"})
    token = mailed("token=")
    if n % 4:
        call("reset password", client, "/reset-password",
             {"token": token, "password": PASSWORD, "password_confirmation": PASSWORD})

# Change the email address.
for client, user in signed_in[:CHANGES]:
    clear_mail()
    if call("change email", client, "/account/email",
            {"new_email": f"{LABEL}-moved{user}@example.com", "current_password": PASSWORD}) == 303:
        found = [p for p in glob.glob(os.path.join(MAIL, "*"))
                 if "/account/email/confirm/" in open(p, encoding="utf-8").read()]
        if found:
            with open(found[0], encoding="utf-8") as f:
                token = re.search(r"/account/email/confirm/([0-9a-zA-Z]+)", f.read()).group(1)
            call("confirm new email", client, f"/account/email/confirm/{token}")

for (step, status), count in sorted(collections.Counter(log).items()):
    print(f"{step:28} {status} {count:6}")
print("requests", len(log), "statuses md5", hashlib.md5(repr(log).encode()).hexdigest())
