"""External SDK interoperability; never install or register the preview as a service."""
import asyncio
import json
import os
import tempfile
import uuid
from pathlib import Path

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from oracle import ROOT, oracle


async def check(path):
    binary = ROOT / "target" / "debug" / ("deck-mcp.exe" if os.name == "nt" else "deck-mcp")
    params = StdioServerParameters(command=str(binary), args=[str(path)])
    async with stdio_client(params) as (reader, writer):
        async with ClientSession(reader, writer) as client:
            await client.initialize()
            assert {t.name for t in (await client.list_tools()).tools} == {
                "desktop_status", "read_profile", "create_profile", "edit_profile", "run_authorized"}
            result = await client.call_tool("create_profile", {"name": "Trabajo 🎛"})
            assert not result.isError
            assert (path / "draft.deckbridge").read_bytes() == oracle.encode(oracle.example("Trabajo 🎛"))
            current = json.loads((await client.call_tool("read_profile", {})).content[0].text)
            control = current["profile"]["deck"]["pages"][0]["buttons"][0]
            control["label"] = "Updated"
            edit = {"revision": current["sha256"], "target": "button", "value": control}
            assert not (await client.call_tool("edit_profile", edit)).isError
            assert (await client.call_tool("edit_profile", edit)).isError
            args = {"action_id": "probe", "request_id": str(uuid.uuid4())}
            denied = await client.call_tool("run_authorized", args)
            assert json.loads(denied.content[0].text)["error"] == "not_allowed"
            (path / "catalog.json").write_text(json.dumps({"mcp": {"probe": {"type": "test_echo"}}}))
            for _ in range(2):
                ack = await client.call_tool("run_authorized", args)
                assert json.loads(ack.content[0].text)["ok"]
    print("MCP SDK stdio: initialize, list, create, read, edit, stale, deny, authorized retry")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(check(Path(tmp)))
