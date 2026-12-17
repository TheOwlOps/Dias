package com.theowlops.dias.api

import com.google.gson.Gson
import com.theowlops.dias.feature.chat.stepLabelFor
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Unit tests for the mobile-ux-redesign contracts: SSE framing, the
 * roster status field (Q3), and the Activity step labels (R9). Pure
 * JVM — no Android framework types are touched.
 */
class RedesignContractTest {

    @Test
    fun `sse accumulator dispatches on blank line with event name`() {
        val events = mutableListOf<Pair<String, String>>()
        val acc = SseEventAccumulator { name, data -> events.add(name to data) }
        acc.feedLine("event: status")
        acc.feedLine("data: {\"phase\":\"token\",\"detail\":\"Xin\"}")
        acc.feedLine("")
        acc.feedLine("event: status")
        acc.feedLine("data: {\"phase\":\"token\",\"detail\":\" chào\"}")
        acc.feedLine("")
        assertEquals(2, events.size)
        assertEquals("status", events[0].first)
        assertEquals("{\"phase\":\"token\",\"detail\":\"Xin\"}", events[0].second)
        assertEquals("{\"phase\":\"token\",\"detail\":\" chào\"}", events[1].second)
    }

    @Test
    fun `sse accumulator defaults name to message and flushes at finish`() {
        val events = mutableListOf<Pair<String, String>>()
        val acc = SseEventAccumulator { name, data -> events.add(name to data) }
        acc.feedLine("data: {\"text\":\"hi\"}")
        acc.finish()
        assertEquals(listOf("message" to "{\"text\":\"hi\"}"), events)
    }

    @Test
    fun `sse accumulator ignores keepalive comments and empty data`() {
        val events = mutableListOf<Pair<String, String>>()
        val acc = SseEventAccumulator { name, data -> events.add(name to data) }
        acc.feedLine(": keep-alive")
        acc.feedLine("")
        acc.finish()
        assertTrue(events.isEmpty())
    }

    @Test
    fun `bot status parses from bots payload and defaults when absent`() {
        val gson = Gson()
        val working = gson.fromJson(
            """{"id":"b1","name":"Diasi","is_active":true,"status":{"state":"working","via":"chat"}}""",
            BotInfo::class.java,
        )
        assertEquals("working", working.status?.state)
        assertEquals("chat", working.status?.via)
        assertTrue(working.status!!.isWorking)

        val legacy = gson.fromJson(
            """{"id":"b2","name":"Coder","is_active":true}""",
            BotInfo::class.java,
        )
        assertNull(legacy.status)
    }

    @Test
    fun `step labels map phases and hide token phases`() {
        assertEquals("Đang suy nghĩ", stepLabelFor("thinking", null, null))
        assertEquals(
            "Dùng công cụ web_search",
            stepLabelFor("tool_call", "web_search · example.com", null),
        )
        assertEquals(
            "Tìm kiếm · example.com",
            stepLabelFor("searching", "web_search · q", "example.com"),
        )
        assertEquals("Hoàn tất", stepLabelFor("done", null, null))
        assertNull(stepLabelFor("token", "chunk", null))
        assertNull(stepLabelFor("reasoning_token", "chunk", null))
    }
}
