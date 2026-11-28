package com.theowlops.boom.api

import okhttp3.Call
import okhttp3.Callback
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.json.JSONObject
import java.io.IOException
import java.net.URLEncoder
import java.util.concurrent.TimeUnit

/**
 * Accumulates raw SSE lines into (event, data) pairs. Pure string logic
 * (no Android types) so the framing rules are unit-testable on the JVM:
 * `event:` sets the name, `data:` lines concatenate, a blank line
 * dispatches. Mirrors the reader the PWA uses for the same wire.
 */
class SseEventAccumulator(private val onEvent: (name: String, data: String) -> Unit) {
    private var name = "message"
    private val data = StringBuilder()

    fun feedLine(line: String) {
        when {
            line.isEmpty() -> dispatch()
            line.startsWith("event:") -> name = line.substring(6).trim()
            line.startsWith("data:") -> data.append(line.substring(5).trim())
        }
    }

    /** Flush a trailing event that arrived without a closing blank line. */
    fun finish() = dispatch()

    private fun dispatch() {
        if (data.isNotEmpty()) onEvent(name, data.toString())
        name = "message"
        data.setLength(0)
    }
}

/**
 * SSE client for the two streaming endpoints Retrofit cannot model:
 * `POST /api/chat` with `Accept: text/event-stream` (real token
 * streaming, R4) and `GET /api/browser/view?bot_id=` (live bot-browser
 * frames, R9 — view-only; the input/control endpoints are never
 * called from mobile). Events arrive on OkHttp threads; listeners must
 * hop to the UI via Compose state or a scope.
 */
class BoomSseClient(baseUrl: String, private val apiToken: String?) {

    interface Listener {
        /** One SSE event; [data] is the parsed JSON payload. */
        fun onEvent(name: String, data: JSONObject)
        fun onFailure(error: Throwable, httpCode: Int?)
        fun onClosed()
    }

    private val base = if (baseUrl.endsWith("/")) baseUrl else "$baseUrl/"
    private val client = OkHttpClient.Builder()
        .connectTimeout(15, TimeUnit.SECONDS)
        // Streams are long-lived by design (a chat turn, an open view):
        // no read timeout, the Call is the cancel handle.
        .readTimeout(0, TimeUnit.SECONDS)
        .build()

    fun streamChat(req: ChatRequest, listener: Listener): Call {
        val payload = JSONObject().apply {
            put("prompt", req.message)
            put("strategy", req.strategy)
            req.sessionId?.let { put("session_id", it) }
            req.botId?.let { put("bot_id", it) }
        }.toString()
        val request = Request.Builder()
            .url(base + "api/chat")
            .header("Accept", "text/event-stream")
            .post(payload.toRequestBody("application/json".toMediaType()))
            .build()
        return enqueue(request, listener)
    }

    fun streamBrowserView(botId: String, listener: Listener): Call {
        val request = Request.Builder()
            .url(base + "api/browser/view?bot_id=" + URLEncoder.encode(botId, "UTF-8"))
            .header("Accept", "text/event-stream")
            .get()
            .build()
        return enqueue(request, listener)
    }

    private fun enqueue(request: Request, listener: Listener): Call {
        val authed = request.newBuilder().apply {
            if (!apiToken.isNullOrBlank()) header("Authorization", "Bearer $apiToken")
        }.build()
        val call = client.newCall(authed)
        call.enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) {
                if (!call.isCanceled()) listener.onFailure(e, null)
            }

            override fun onResponse(call: Call, response: Response) {
                response.use {
                    if (!it.isSuccessful) {
                        listener.onFailure(IOException("HTTP ${it.code}"), it.code)
                        return
                    }
                    val source = it.body?.source()
                    if (source == null) {
                        listener.onClosed()
                        return
                    }
                    val acc = SseEventAccumulator { name, data ->
                        try {
                            listener.onEvent(name, JSONObject(data))
                        } catch (_: Exception) {
                            // Non-JSON event payloads are not part of
                            // either contract; skip them.
                        }
                    }
                    try {
                        while (!call.isCanceled()) {
                            val line = source.readUtf8Line() ?: break
                            acc.feedLine(line)
                        }
                        acc.finish()
                    } catch (e: IOException) {
                        if (!call.isCanceled()) listener.onFailure(e, null)
                        return
                    }
                    if (!call.isCanceled()) listener.onClosed()
                }
            }
        })
        return call
    }
}
