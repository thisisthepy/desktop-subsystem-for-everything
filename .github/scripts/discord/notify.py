#!/usr/bin/env python3
"""Tells a Discord channel of a new issue or a new version (.github/workflows/discord.yml).

Everything here comes from GitHub's own event or its API. A webhook's address is a secret: whoever has it can
write to the channel, so it is never printed, not even in an error.
"""
import json
import os
import re
import sys
import urllib.error
import urllib.request

SUBSYSTEMS = ("DSA", "DSL", "DSW", "DSG", "DSX")
COLOURS = {"bug": 0xE5484D, "enhancement": 0x30A46C, "other": 0x3E63DD, "release": 0xF5A524, "early": 0x8E8C99}
VERSION = re.compile(r"v[0-9]+[.][0-9]+[.][0-9]+([-.][0-9A-Za-z.-]+)?")


def sections(body):
    """The answers of an issue form: GitHub writes each one below the question as a heading."""
    found, name = {}, None
    for line in (body or "").replace("\r\n", "\n").split("\n"):
        if line.startswith("### "):
            name = line[4:].strip()
            found[name] = []
        elif name is not None:
            found[name].append(line)
    answers = {name: "\n".join(lines).strip() for name, lines in found.items()}
    return {name: text for name, text in answers.items() if text and text != "_No response_"}


def answer(answers, *words):
    """The answer whose question has one of these words."""
    return next((text for word in words for name, text in answers.items() if word in name), None)


def subsystem(answers, repository):
    """What the form names, and for an issue without the form what the repository is of."""
    named = re.search(r"\b(DS[ALWGX])\b", answer(answers, "Which one is it?") or "")
    if named:
        return named.group(1)
    return "DSA" if repository.endswith("-for-android") else "DSX"


def short(text, most):
    """The text without pictures and comments, cut at a word."""
    text = re.sub(r"<!--.*?-->", "", text or "", flags=re.S)
    text = re.sub(r"!\[[^\]]*\]\([^)]*\)|<(img|video)[^>]*>", "", text)
    text = re.sub(r"\n{3,}", "\n\n", text).strip()
    return text if len(text) <= most else text[:most].rsplit(" ", 1)[0].rstrip() + " …"


def message_of_issue(issue, repository):
    answers = sections(issue.get("body"))
    which = subsystem(answers, repository)
    labels = {label["name"] for label in issue.get("labels", [])}
    kind = "bug" if "bug" in labels else "enhancement" if "enhancement" in labels else "other"
    fields = [("Version", answer(answers, "Version")), ("Runs on", answer(answers, "Your computer runs")), ("App", answer(answers, "App and its version"))]
    embed = {
        "title": short(f"#{issue['number']} {issue['title']}", 250),
        "url": issue["html_url"],
        "description": short(answer(answers, "What happened?", "What do you want to do?") or issue.get("body"), 400),
        "color": COLOURS[kind],
        "author": {"name": issue["user"]["login"], "url": issue["user"]["html_url"], "icon_url": issue["user"]["avatar_url"]},
        "fields": [{"name": name, "value": short(value, 100), "inline": True} for name, value in fields if value],
        "footer": {"text": which},
        "timestamp": issue["created_at"],
    }
    return which, {"embeds": [embed], "allowed_mentions": {"parse": []}}


def message_of_release(release, repository):
    name = "DSA" if repository.endswith("-for-android") else "DSX"
    early = release["prerelease"]
    embed = {
        "title": f"{name} {release['tag_name']}",
        "url": release["html_url"],
        "description": short(re.sub(r"(?m)^#{1,6} +(.*)$", r"**\1**", release.get("body") or ""), 900),
        "color": COLOURS["early" if early else "release"],
        "footer": {"text": "Pre-release" if early else "Release"},
        "timestamp": release["published_at"],
    }
    said = f"🧪 A pre-release of **{name}** is out." if early else f"🎉 A new version of **{name}** is out!"
    return {"content": said, "embeds": [embed], "allowed_mentions": {"parse": []}}


def is_version(release):
    """An image of Android is a release on GitHub as well, and no news to anybody."""
    return not release.get("draft") and bool(VERSION.fullmatch(release["tag_name"]))


def github(path, body=None):
    request = urllib.request.Request(f"https://api.github.com/{path}", json.dumps(body).encode() if body is not None else None,
                                     {"Authorization": f"Bearer {os.environ['GH_TOKEN']}", "Accept": "application/vnd.github+json", "User-Agent": "discord-notify"})
    with urllib.request.urlopen(request, timeout=30) as answered:
        return json.load(answered)


def send(channel, message):
    """Sends it, or says why not. The address stays out of every line."""
    address = os.environ.get(f"DISCORD_{channel}", "").strip()
    if not address:
        print(f"::notice::There is no secret DISCORD_{channel}, so nobody was told.")
        return True
    request = urllib.request.Request(address, json.dumps(message).encode(), {"Content-Type": "application/json", "User-Agent": "DiscordBot (https://github.com/thisisthepy, 1)"})
    try:
        with urllib.request.urlopen(request, timeout=30):
            print(f"told DISCORD_{channel}")
            return True
    except urllib.error.HTTPError as error:
        print(f"::error::Discord answered {error.code} for DISCORD_{channel}: {error.read(300).decode('utf-8', 'replace')}")
    except (urllib.error.URLError, ValueError) as error:
        print(f"::error::DISCORD_{channel} was not reached: {type(error).__name__}")
    return False


def tell_issue(issue, repository):
    which, message = message_of_issue(issue, repository)
    try:
        github(f"repos/{repository}/issues/{issue['number']}/labels", {"labels": [which.lower()]})
    except urllib.error.HTTPError as error:
        print(f"::warning::The label {which.lower()} was not added: {error.code}")
    return send("GENERAL" if which == "DSX" else f"ISSUE_{which}", message)


def main():
    repository, event = os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_EVENT_NAME"]
    with open(os.environ["GITHUB_EVENT_PATH"], encoding="utf-8") as file:
        happened = json.load(file)
    releases, done = [], True
    if event == "issues":
        done = tell_issue(happened["issue"], repository)
    elif event == "release":
        releases = [happened["release"]]
    elif event == "workflow_run":
        began = happened["workflow_run"]["created_at"]
        releases = [one for one in github(f"repos/{repository}/releases?per_page=30") if (one["published_at"] or "") >= began]
    else:
        number, tag = os.environ.get("ISSUE", ""), os.environ.get("TAG", "")
        if re.fullmatch(r"[0-9]+", number):
            done = tell_issue(github(f"repos/{repository}/issues/{number}"), repository)
        if VERSION.fullmatch(tag):
            releases = [github(f"repos/{repository}/releases/tags/{tag}")]
    for release in filter(is_version, releases):
        done = send("GENERAL", message_of_release(release, repository)) and done
    return 0 if done else 1


if __name__ == "__main__":
    sys.exit(main())
