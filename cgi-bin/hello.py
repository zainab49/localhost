#!/usr/bin/env python3
"""Simple CGI script demonstrating CGI support."""

import os
import sys
from datetime import datetime

# CGI response must start with headers
print("Content-Type: text/html; charset=utf-8")
print()  # blank line separates headers from body

method = os.environ.get("REQUEST_METHOD", "GET")
query  = os.environ.get("QUERY_STRING", "")
path   = os.environ.get("PATH_INFO", "")
host   = os.environ.get("HTTP_HOST", "localhost")

# Read POST body if present
body = ""
if method == "POST":
    try:
        length = int(os.environ.get("CONTENT_LENGTH", 0))
        if length > 0:
            body = sys.stdin.read(length)
    except Exception:
        pass

print(f"""<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>CGI Hello</title>
  <link rel="stylesheet" href="/style.css">
</head>
<body>
<div class="wrap">
<div class="hero">
  <span class="badge">🐍</span>
  <span class="status-pill"><span class="dot"></span> CGI executed</span>
</div>
<h1>Python 3 CGI</h1>
<p class="lead">Executed at <code>{datetime.utcnow().strftime('%Y-%m-%d %H:%M:%S UTC')}</code></p>

<h2>Request Info</h2>
<table>
  <tr><th>Variable</th><th>Value</th></tr>
  <tr><td>REQUEST_METHOD</td><td>{method}</td></tr>
  <tr><td>QUERY_STRING</td><td>{query}</td></tr>
  <tr><td>PATH_INFO</td><td>{path}</td></tr>
  <tr><td>HTTP_HOST</td><td>{host}</td></tr>
  <tr><td>SERVER_SOFTWARE</td><td>{os.environ.get('SERVER_SOFTWARE', '')}</td></tr>
</table>

<h2>All Environment Variables</h2>
<table>
  <tr><th>Name</th><th>Value</th></tr>
  {''.join(f"<tr><td>{k}</td><td>{v}</td></tr>" for k, v in sorted(os.environ.items()))}
</table>

{'<h2>POST body</h2><pre>' + body + '</pre>' if body else ''}

<h2>Test POST</h2>
<div class="card">
<form class="upload" method="POST" action="/cgi-bin/hello.py">
  <input type="text" name="msg" placeholder="Type something…">
  <button type="submit">Send</button>
</form>
</div>

<div class="footer">
  <span>localhost-rs · CGI</span>
  <span>Python 3</span>
</div>
</div>
</body>
</html>""")
