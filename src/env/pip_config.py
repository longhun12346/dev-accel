"""Use pip's own file selection and Python's native INI parser; never write here.

Mutated content is returned as JSON so Rust can persist it through the same
durable atomic-write implementation as the recovery journal.
"""
import configparser
import io
import json
import os
import sys

action = sys.argv[1]
if action == "path":
    from pip._internal.configuration import Configuration, kinds

    explicit = os.environ.pop("PIP_CONFIG_FILE", None)
    if explicit and os.path.normcase(explicit) == os.path.normcase(os.devnull):
        raise RuntimeError("pip configuration is disabled")
    if explicit:
        path = os.path.abspath(explicit)
    else:
        config = Configuration(isolated=False, load_only=kinds.USER)
        config.load()
        path = config.get_file_to_edit()
    if not path:
        raise RuntimeError("pip has no writable user configuration")
    print(json.dumps(os.path.abspath(path)))
else:
    path = sys.argv[2]
    parser = configparser.RawConfigParser()
    parser.read(path, encoding="utf-8-sig")
    if action == "get":
        print(json.dumps(parser.get("global", "index-url", fallback=None)))
    else:
        if action == "set":
            if not parser.has_section("global"):
                parser.add_section("global")
            parser.set("global", "index-url", sys.argv[3])
        elif action == "unset":
            parser.remove_option("global", "index-url")
        else:
            raise RuntimeError("unsupported configuration action")
        output = io.StringIO()
        parser.write(output)
        print(json.dumps(output.getvalue()))
