"""Run `docker pull` against a stand-in daemon that answers with crafted streams.

The runner logs the lines `docker pull {image}` prints (DockerCommandManager.cs:96-100),
so the docker CLI's display of the engine's pull stream decides the job log.
This script records that display. It runs on the test machine with the system
Python (3.9 or later, standard library only) and the docker CLI, next to
docker_refprobe.py, whose stand-in daemon it uses.

Every case is the status and body of the image pull answer. The cases cover the
display rules of the CLI's jsonmessage package (progress, id, stream, status,
aux, errorDetail), the JSON reading of the message fields (key casing, null,
repeated keys, wrong types, broken JSON) and the error answers of the engine.
The first output line holds the client version; every other line holds one
case, its body in base64, and the CLI's stdout, stderr and exit code.

    python3 docker_pullprobe.py OUTPUT_FILE

OUTPUT_FILE must not exist.
"""

from __future__ import annotations

import base64
import json
import os
import sys
import tempfile
import threading

from docker_refprobe import Daemon, Server, client_env, client_line, run

IMAGE = "busybox:1"

DISPLAY = [
    ("empty", 200, b""),
    ("status", 200, b'{"status":"Pulling from library/busybox","id":"1"}\n'),
    ("status only", 200, b'{"status":"Digest: sha256:0"}\n'),
    ("empty progress", 200, b'{"status":"Pulling fs layer","progressDetail":{},"id":"a1"}\n'),
    ("hidden counts", 200, b'{"status":"Download complete","progressDetail":{"hidecounts":true},"id":"a1"}\n'),
    ("current", 200, b'{"status":"Downloading","progressDetail":{"current":1},"id":"a1"}\n'),
    ("total", 200, b'{"status":"Downloading","progressDetail":{"total":1},"id":"a1"}\n'),
    ("negative current", 200, b'{"status":"Downloading","progressDetail":{"current":-1,"total":-1},"id":"a1"}\n'),
    ("units only", 200, b'{"status":"Extracting","progressDetail":{"units":"s","start":5},"id":"a1"}\n'),
    ("progress text", 200, b'{"status":"Downloading","progress":"[=>  ]","id":"a1"}\n'),
    ("stream", 200, b'{"stream":"step one"}\n{"stream":"step two\\n"}\n'),
    ("stream and status", 200, b'{"stream":"from stream\\n","status":"from status"}\n'),
    ("stream with progress", 200, b'{"stream":"hidden\\n","progressDetail":{"current":1}}\n'),
    ("id and stream", 200, b'{"stream":"text\\n","id":"a1"}\n'),
    ("empty id", 200, b'{"status":"no id","id":""}\n'),
    ("empty message", 200, b"{}\n"),
    ("aux", 200, b'{"aux":{"ID":"sha256:0"},"status":"hidden"}\n{"status":"after"}\n'),
    ("aux null", 200, b'{"aux":null,"status":"shown"}\n'),
    ("aux scalar", 200, b'{"aux":0,"status":"hidden"}\n'),
    (
        "error detail",
        200,
        b'{"status":"before"}\n{"errorDetail":{"message":"it failed"},"error":"it failed"}\n{"status":"after"}\n',
    ),
    ("error detail with code", 200, b'{"errorDetail":{"code":500,"message":"engine failed"}}\n'),
    ("error detail with 404", 200, b'{"errorDetail":{"code":404,"message":"not here"}}\n'),
    ("empty error detail", 200, b'{"errorDetail":{}}\n'),
    ("error detail null", 200, b'{"errorDetail":null,"status":"shown"}\n'),
    ("error text only", 200, b'{"error":"only text","status":"shown"}\n'),
    ("error with status", 200, b'{"errorDetail":{"message":"failed"},"status":"not shown"}\n'),
    ("control text", 200, b'{"status":"a\\rb\\u0000c\\td"}\n'),
    ("line breaks", 200, b'{"status":"one\\ntwo"}\n{"stream":"three\\r\\nfour"}\n'),
    ("unicode", 200, '{"status":"çalışıyor ✓ \U0001f600"}\n'.encode()),
    ("escaped unicode", 200, b'{"status":"\\u00e7\\ud83d\\ude00"}\n'),
    ("lone surrogate", 200, b'{"status":"a\\ud800b"}\n'),
    ("invalid utf-8", 200, b'{"status":"a\xffb"}\n'),
    ("unknown field", 200, b'{"status":"shown","extra":[1,{"x":null}],"time":5}\n'),
]

JSON_READING = [
    ("upper key", 200, b'{"STATUS":"upper"}\n'),
    ("title key", 200, b'{"Status":"title","ID":"a1"}\n'),
    ("long s key", 200, '{"ſtatus":"long s"}\n'.encode()),
    ("kelvin key", 200, '{"status":"k","progressDetail":{"hidecounts":true},"id":"K"}\n'.encode()),
    ("mixed detail keys", 200, b'{"ProgressDetail":{"CURRENT":1},"status":"hidden"}\n'),
    ("error detail key", 200, b'{"ERRORDETAIL":{"MESSAGE":"upper failed"}}\n'),
    ("repeated key", 200, b'{"status":"first","status":"second"}\n'),
    ("exact then folded", 200, b'{"status":"exact","STATUS":"folded"}\n'),
    ("folded then exact", 200, b'{"STATUS":"folded","status":"exact"}\n'),
    (
        "repeated detail joins",
        200,
        b'{"status":"s","progressDetail":{"current":5},"progressDetail":{"hidecounts":true}}\n',
    ),
    ("detail then null", 200, b'{"status":"s","progressDetail":{"current":5},"progressDetail":null}\n'),
    ("repeated error detail", 200, b'{"errorDetail":{"message":"kept"},"errorDetail":{"code":500}}\n'),
    ("null status", 200, b'{"status":null}\n'),
    ("null id", 200, b'{"status":"s","id":null}\n'),
    ("null progress", 200, b'{"status":"s","progressDetail":null}\n'),
    ("null current", 200, b'{"status":"s","progressDetail":{"current":null}}\n'),
    ("null message", 200, b'{"errorDetail":{"message":null}}\n'),
    ("top null", 200, b"null\n"),
    ("number status", 200, b'{"status":5}\n'),
    ("bool id", 200, b'{"status":"s","id":true}\n'),
    ("text current", 200, b'{"status":"s","progressDetail":{"current":"5"}}\n'),
    ("float current", 200, b'{"status":"s","progressDetail":{"current":1.5}}\n'),
    ("exponent current", 200, b'{"status":"s","progressDetail":{"current":1e3}}\n'),
    ("huge current", 200, b'{"status":"s","progressDetail":{"current":99999999999999999999}}\n'),
    ("text progress", 200, b'{"status":"s","progressDetail":"x"}\n'),
    ("text error detail", 200, b'{"status":"s","errorDetail":"x"}\n'),
    ("float code", 200, b'{"errorDetail":{"code":1.5,"message":"m"}}\n'),
    ("type error then field", 200, b'{"status":5,"id":"a1"}\n{"status":"after"}\n'),
    ("top array", 200, b'[{"status":"s"}]\n'),
    ("top string", 200, b'"text"\n'),
    ("top number", 200, b"5\n"),
]

FRAMING = [
    ("no separator", 200, b'{"status":"a"}{"status":"b"}'),
    ("spaces", 200, b' \t\r\n{"status":"a"}  \n\n {"status":"b"} '),
    ("no final newline", 200, b'{"status":"a"}'),
    ("byte order mark", 200, b'\xef\xbb\xbf{"status":"a"}\n'),
    ("garbage", 200, b"garbage\n"),
    ("garbage after", 200, b'{"status":"a"}\ngarbage\n'),
    ("cut object", 200, b'{"status":"a"}\n{"status":'),
    ("cut string", 200, b'{"status":"a'),
    ("extra brace", 200, b'{"status":"a"}}\n'),
    ("trailing comma", 200, b'{"status":"a",}\n'),
    ("single quotes", 200, b"{'status':'a'}\n"),
    ("bad escape", 200, b'{"status":"a\\x"}\n'),
    ("raw control", 200, b'{"status":"a\x01b"}\n'),
    ("deep nesting", 200, b'{"extra":' + b"[" * 10001 + b"]" * 10001 + b',"status":"deep"}\n'),
]

SYNTAX = [
    ("after key", 200, b'{"status" "a"}\n'),
    ("after pair", 200, b'{"status":"a" "id":"b"}\n'),
    ("after element", 200, b'{"extra":[1 2],"status":"a"}\n'),
    ("short true", 200, b'{"status":tru}\n'),
    ("bad false", 200, b'{"status":fals}\n'),
    ("bad null", 200, b'{"status":nul}\n'),
    ("capital true", 200, b'{"status":True}\n'),
    ("lone minus", 200, b'{"status":-}\n'),
    ("leading zero", 200, b'{"status":01}\n'),
    ("bare point", 200, b'{"status":1.}\n'),
    ("bare exponent", 200, b'{"status":1e}\n'),
    ("plus sign", 200, b'{"status":+1}\n'),
    ("point first", 200, b'{"status":.5}\n'),
    ("cut after key", 200, b'{"status"'),
    ("open brace only", 200, b"{"),
    ("close bracket", 200, b"]\n"),
    ("comma after value", 200, b'{"status":"a"},\n'),
    ("short unicode escape", 200, b'{"status":"\\u12"}\n'),
    ("bad unicode escape", 200, b'{"status":"\\uZZZZ"}\n'),
    ("raw tab", 200, b'{"status":"a\tb"}\n'),
    ("raw delete", 200, b'{"status":"a\x7fb"}\n'),
    ("raw newline", 200, b'{"status":"a\nb"}\n'),
    ("depth 10000", 200, b'{"extra":' + b"[" * 9999 + b"]" * 9999 + b',"status":"deep"}\n'),
    ("depth 10001", 200, b'{"extra":' + b"[" * 10000 + b"]" * 10000 + b',"status":"deep"}\n'),
    ("syntax after type error", 200, b'{"status":5,"id":}\n'),
    ("two type errors", 200, b'{"id":true,"status":5}\n'),
    ("type error in unknown field", 200, b'{"extra":{"status":5},"status":"a"}\n'),
    ("escaped key", 200, b'{"\\u0073tatus":"escaped key"}\n'),
    ("object status", 200, b'{"status":{}}\n'),
    ("array status", 200, b'{"status":[]}\n'),
    ("text hidecounts", 200, b'{"status":"s","progressDetail":{"hidecounts":"true"}}\n'),
    ("number hidecounts", 200, b'{"status":"s","progressDetail":{"hidecounts":1}}\n'),
    ("number units", 200, b'{"status":"s","progressDetail":{"units":5}}\n'),
    ("text code", 200, b'{"errorDetail":{"code":"500","message":"m"}}\n'),
    ("negative zero", 200, b'{"status":"s","id":"a1","progressDetail":{"current":-0}}\n'),
    ("capital exponent", 200, b'{"status":"s","progressDetail":{"current":1E2}}\n'),
    ("int64 max", 200, b'{"status":"s","progressDetail":{"current":9223372036854775807}}\n'),
    ("int64 over", 200, b'{"status":"s","progressDetail":{"current":9223372036854775808}}\n'),
    ("int64 min", 200, b'{"status":"s","progressDetail":{"total":-9223372036854775808}}\n'),
    ("code over int", 200, b'{"errorDetail":{"code":9223372036854775808,"message":"m"}}\n'),
    ("zero point zero", 200, b'{"status":"s","progressDetail":{"current":0.0}}\n'),
    ("whitespace only", 200, b" \n\t\r\n"),
    ("bad utf-8 key", 200, b'{"st\xffatus":"x","status":"after"}\n'),
    ("underscore key", 200, b'{"status":"s","progress_detail":{"current":1}}\n'),
    ("dash key", 200, b'{"status":"s","progress-detail":{"current":1}}\n'),
    ("folded key path", 200, b'{"PROGRESSDETAIL":{"Current":"x"}}\n'),
    ("value then null", 200, b'{"status":"kept","status":null}\n'),
    ("current then null", 200, b'{"status":"s","progressDetail":{"current":1,"current":null}}\n'),
    ("aux then null", 200, b'{"aux":{"a":1},"aux":null,"status":"shown"}\n'),
    ("printable invalid", 200, "\u00e7\n".encode()),
    ("mark invalid", 200, "\u0301\n".encode()),
    ("space invalid", 200, "\u00a0\n".encode()),
    ("astral invalid", 200, "\U0001f600\n".encode()),
    ("byte invalid", 200, b"\xff\n"),
    ("delete invalid", 200, b"\x7f\n"),
    ("backslash invalid", 200, b"\\\n"),
    ("quote invalid", 200, b"'\n"),
    ("unicode escape at end", 200, b'{"status":"\\u1'),
    ("escape at end", 200, b'{"status":"\\'),
    ("invalid after element", 200, b'{"extra":[1,x],"status":"a"}\n'),
    ("literal at end", 200, b'{"status":tr'),
    ("high surrogate then text", 200, b'{"status":"\\ud83dx"}\n'),
    ("two high surrogates", 200, b'{"status":"\\ud83d\\ud83d\\ude00"}\n'),
    ("low surrogate alone", 200, b'{"status":"\\ude00"}\n'),
]

EDGES = [
    ("cut three-byte", 200, b'{"status":"a\xe2\x82b"}\n'),
    ("cut four-byte", 200, b'{"status":"a\xf0\x9f\x98b"}\n'),
    ("overlong", 200, b'{"status":"a\xc0\xafb"}\n'),
    ("encoded surrogate", 200, b'{"status":"a\xed\xa0\x80b"}\n'),
    ("cut before quote", 200, b'{"status":"a\xe2"}\n'),
    ("over unicode", 200, b'{"status":"a\xf4\x90\x80\x80b"}\n'),
    ("lone continuation", 200, b'{"status":"a\x80\x80b"}\n'),
    ("number then letter", 200, b"5x"),
    ("literal then letter", 200, b"truex"),
    ("top true", 200, b"true\n"),
    ("number at end", 200, b"5"),
    ("string then letter", 200, b'"a"x'),
    ("object then number", 200, b'{"status":"a"}5'),
    ("null then letter", 200, b"nullx"),
    ("null then object", 200, b'null{"status":"b"}'),
    ("cut number in object", 200, b'{"status":5'),
    ("cut literal top", 200, b"nu"),
    ("private use invalid", 200, "\ue000\n".encode()),
    ("unassigned invalid", 200, "\u0378\n".encode()),
    ("format invalid", 200, "\U000e0001\n".encode()),
    ("line separator invalid", 200, "\u2028\n".encode()),
    ("bell invalid", 200, b"\x07\n"),
    ("vertical tab invalid", 200, b"\x0b\n"),
    ("form feed invalid", 200, b"\x0c\n"),
    ("backspace invalid", 200, b"\x08\n"),
    ("nul invalid", 200, b"\x00\n"),
    ("cut rune invalid", 200, b"\xe2\x82\n"),
    ("continuation invalid", 200, b"\x80\n"),
    ("quote in literal", 200, b'{"status":t"}\n'),
    ("escape with rune", 200, b'{"status":"\\\xc3\xa7"}\n'),
    ("escape with bad byte", 200, b'{"status":"\\\xff"}\n'),
    ("unicode escape with rune", 200, b'{"status":"\\u12\xc3\xa7"}\n'),
    ("unicode escape with newline", 200, b'{"status":"\\u1\n"}\n'),
    ("unicode escape cut", 200, b'{"status":"\\u12'),
    ("escaped tab", 200, b'{"status":"\\\t"}\n'),
    ("upper unicode escape", 200, b'{"status":"\\u00E7"}\n'),
    ("all escapes", 200, b'{"status":"\\"\\\\\\/\\b\\f\\n\\r\\t"}\n'),
    ("low then high surrogate", 200, b'{"status":"\\ude00\\ud83d"}\n'),
    ("high then bad escape", 200, b'{"status":"\\ud83d\\x"}\n'),
    ("high then short escape", 200, b'{"status":"\\ud83d\\u12"}\n'),
    ("high then letter escape", 200, b'{"status":"\\ud83d\\u0041"}\n'),
    ("plus exponent", 200, b'{"status":"s","progressDetail":{"current":1e+2}}\n'),
    ("sign without digits", 200, b'{"status":1e+}\n'),
    ("minus letter", 200, b'{"status":-a}\n'),
    ("int64 under", 200, b'{"status":"s","progressDetail":{"current":-9223372036854775809}}\n'),
    ("number key", 200, b'{5:"a"}\n'),
    ("empty key", 200, b'{"":"a","status":"b"}\n'),
    ("number message", 200, b'{"errorDetail":{"message":5}}\n'),
    ("bool code", 200, b'{"errorDetail":{"code":true,"message":"m"}}\n'),
    ("array progress", 200, b'{"status":"s","progressDetail":[]}\n'),
    ("array error detail", 200, b'{"errorDetail":[1]}\n'),
    ("aux and error", 200, b'{"aux":1,"errorDetail":{"message":"hidden"}}\n'),
    ("error and progress", 200, b'{"errorDetail":{"message":"wins"},"progressDetail":{"current":1}}\n'),
    ("unknown detail field", 200, b'{"status":"s","progressDetail":{"extra":"x","units":"u"}}\n'),
    ("null units", 200, b'{"status":"s","progressDetail":{"units":null}}\n'),
    ("start only", 200, b'{"status":"s","progressDetail":{"start":9},"id":"a1"}\n'),
    ("deep aux", 200, b'{"aux":' + b"[" * 50 + b"]" * 50 + b',"status":"hidden"}\n'),
    ("type error then syntax next", 200, b'{"status":5}\n{"status":}\n'),
    ("text kind", 200, b'{"status":"s","progressDetail":{"total":"x"}}\n'),
    ("escape space", 200, b'{"status":"\\ "}\n'),
    ("escape backtick", 200, b'{"status":"\\`"}\n'),
    ("unicode escape space", 200, b'{"status":"\\u1 23"}\n'),
    ("unicode escape backtick", 200, b'{"status":"\\u1`23"}\n'),
    ("unicode escape replacement", 200, b'{"status":"\\u\xef\xbf\xbdx"}\n'),
    ("unicode escape mark", 200, b'{"status":"\\u1\xcc\x81x"}\n'),
    ("unicode escape cut rune", 200, b'{"status":"\\u123\xc3\xa7"}\n'),
]

ANSWERS = [
    ("404 message", 404, b'{"message":"pull access denied for example/absent"}\n'),
    ("500 message", 500, b'{"message":"engine failed"}\n'),
    ("400 message", 400, b'{"message":"bad parameter"}\n'),
    ("500 empty", 500, b""),
    ("500 text", 500, b"plain failure\n"),
    ("500 no message", 500, b'{"error":"x"}\n'),
    ("500 empty message", 500, b'{"message":""}\n'),
    ("401 message", 401, b'{"message":"unauthorized"}\n'),
]


def cases() -> list[tuple[str, int, bytes]]:
    """The cases in order: display rules, JSON reading, framing, syntax errors, edges, engine errors."""
    return DISPLAY + JSON_READING + FRAMING + SYNTAX + EDGES + ANSWERS


def main(output: str) -> None:
    with tempfile.TemporaryDirectory() as work, open(output, "x", encoding="utf-8") as file:
        socket_path = os.path.join(work, "docker.sock")
        config = os.path.join(work, "config")
        os.mkdir(config, 0o700)
        server = Server(socket_path, Daemon)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = client_env(socket_path, config)
        file.write(json.dumps(client_line(server, env)) + "\n")
        for name, status, body in cases():
            server.pull = (status, body)
            result = run(server, env, ["docker", "pull", IMAGE])
            del result["requests"]
            line = {"case": name, "status": status, "body": base64.b64encode(body).decode("ascii"), **result}
            file.write(json.dumps(line) + "\n")
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
