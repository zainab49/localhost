#!/usr/bin/env python3
"""CGI test script — reports the request method, query string and POST body.

Kept deliberately plain-text so automated tests can grep the output for the
markers "CGI", "Request Method" and "Query String".
"""

import os
import sys

# CGI response must start with headers, then a blank line, then the body.
print("Content-Type: text/plain; charset=utf-8")
print()  # blank line separates headers from body

method = os.environ.get("REQUEST_METHOD", "GET")
query = os.environ.get("QUERY_STRING", "")

# Read POST body if present
body = ""
if method == "POST":
    try:
        length = int(os.environ.get("CONTENT_LENGTH", 0))
        if length > 0:
            body = sys.stdin.read(length)
    except Exception:
        pass

print("CGI Test Script")
print(f"Request Method: {method}")
print(f"Query String: {query}")
print(f"POST Body: {body}")
