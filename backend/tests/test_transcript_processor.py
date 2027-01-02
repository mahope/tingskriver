import json
import os
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import AsyncMock, patch

from pydantic_ai.models.test import TestModel


class FakeOpenAI(BaseHTTPRequestHandler):
    """Follows OpenAI's documentation: the current models accept function calls
    in the Responses API, and in Chat Completions only without reasoning."""

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        tools = request.get("tools") or []
        if self.path.endswith("/responses"):
            status, body = 200, self.response(request["model"], tools[0]["name"])
        elif tools and request.get("reasoning_effort") != "none":
            status, body = 400, {"error": {"message": "Function tools need the Responses API"}}
        else:
            status, body = 404, {"error": {"message": "Not part of this test"}}
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    @staticmethod
    def response(model, tool):
        section = {"title": "Test", "blocks": []}
        names = ("People", "SessionSummary", "CriticalDeadlines", "KeyItemsDecisions",
                 "ImmediateActionItems", "NextSteps")
        summary = {name: section for name in names}
        summary["MeetingName"] = "Budget"
        summary["MeetingNotes"] = {"meeting_name": "Budget", "sections": []}
        return {
            "id": "resp_1", "object": "response", "created_at": 1, "status": "completed",
            "model": model, "parallel_tool_calls": True, "tool_choice": "auto", "tools": [],
            "output": [{"type": "function_call", "id": "fc_1", "call_id": "call_1",
                        "name": tool, "arguments": json.dumps(summary), "status": "completed"}],
        }

    def log_message(self, *args):
        pass


class TranscriptProcessorTests(unittest.IsolatedAsyncioTestCase):
    @classmethod
    def setUpClass(cls):
        database = cls.enterClassContext(tempfile.TemporaryDirectory())
        cls.enterClassContext(
            patch.dict(os.environ, {"DATABASE_PATH": os.path.join(database, "test.db")})
        )
        import transcript_processor

        cls.module = transcript_processor

    async def test_returns_structured_summary_from_agent(self):
        processor = self.module.TranscriptProcessor()
        with (
            patch.object(self.module.db, "get_api_key", AsyncMock(return_value="test-key")),
            patch.object(self.module, "OpenAIResponsesModel", return_value=TestModel()),
        ):
            chunks, summaries = await processor.process_transcript(
                "The team agreed to meet on Monday.", "openai", "test-model"
            )

        self.assertEqual(chunks, 1)
        self.assertEqual(len(summaries), 1)
        self.module.SummaryResponse.model_validate_json(summaries[0])

    async def test_openai_returns_a_summary_from_the_current_models(self):
        server = HTTPServer(("127.0.0.1", 0), FakeOpenAI)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        address = {"OPENAI_BASE_URL": f"http://127.0.0.1:{server.server_port}/v1"}
        processor = self.module.TranscriptProcessor()
        for model in ("gpt-6-luna", "gpt-6.2-sol"):
            with (
                self.subTest(model),
                patch.dict(os.environ, address),
                patch.object(self.module.db, "get_api_key", AsyncMock(return_value="test-key")),
            ):
                chunks, summaries = await processor.process_transcript(
                    "The team agreed to meet on Monday.", "openai", model
                )
                self.assertEqual(chunks, 1)
                self.assertEqual(len(summaries), 1)
                self.assertEqual(json.loads(summaries[0])["MeetingName"], "Budget")

    async def test_ollama_uses_local_client_without_creating_an_agent(self):
        processor = self.module.TranscriptProcessor()
        section = {"title": "Test", "blocks": []}
        summary = self.module.SummaryResponse(
            MeetingName="Test meeting",
            People=section,
            SessionSummary=section,
            CriticalDeadlines=section,
            KeyItemsDecisions=section,
            ImmediateActionItems=section,
            NextSteps=section,
            MeetingNotes={"meeting_name": "Test meeting", "sections": []},
        )
        local_chat = AsyncMock(return_value=summary)
        with (
            patch.object(processor, "chat_ollama_model", local_chat),
            patch.object(self.module, "Agent") as agent,
            patch.object(self.module, "OpenAIResponsesModel") as openai_model,
        ):
            chunks, summaries = await processor.process_transcript(
                "The team agreed to meet on Monday.", "ollama", "llama-test"
            )

        self.assertEqual((chunks, summaries), (1, [summary.model_dump_json()]))
        local_chat.assert_awaited_once_with(
            "llama-test", "The team agreed to meet on Monday.", ""
        )
        agent.assert_not_called()
        openai_model.assert_not_called()
