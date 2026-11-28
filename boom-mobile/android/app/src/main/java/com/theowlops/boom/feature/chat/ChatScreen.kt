package com.theowlops.boom.feature.chat

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.slideInVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.DesktopWindows
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.snapshots.SnapshotStateList
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import com.theowlops.boom.api.ApiResult
import com.theowlops.boom.api.BoomApiService
import com.theowlops.boom.api.BoomSseClient
import com.theowlops.boom.api.BotInfo
import com.theowlops.boom.api.BotsResponse
import com.theowlops.boom.api.ChatRequest
import com.theowlops.boom.api.ChatResponse
import com.theowlops.boom.api.HealthResponse
import com.theowlops.boom.api.ProviderConfigRequest
import com.theowlops.boom.api.ProvidersResponse
import com.theowlops.boom.api.safeCall
import com.theowlops.boom.core.ui.theme.BoomBubbleUser
import com.theowlops.boom.core.ui.theme.BoomBubbleUserInk
import com.theowlops.boom.core.ui.theme.BoomTheme
import com.theowlops.boom.data.ConnectionStatus
import com.theowlops.boom.core.ui.components.BotAvatar
import com.theowlops.boom.core.ui.components.BotAvatarStatus
import com.theowlops.boom.core.ui.components.BoomiStatus
import com.theowlops.boom.core.ui.components.MarkdownText
import com.theowlops.boom.core.ui.motion.BoomEasing
import com.theowlops.boom.core.ui.motion.BoomMotion
import com.theowlops.boom.core.ui.motion.isReducedMotion
import com.theowlops.boom.core.ui.motion.motionSpec
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import okhttp3.Call
import org.json.JSONObject
import retrofit2.HttpException
import java.io.IOException
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/** A single chat message in the conversation. */
data class ChatMessage(
    val text: String,
    val isUser: Boolean,
    val timestamp: Long,
    /** Reflects in the bot avatar; user messages ignore it. Defaults to [BoomiStatus.IDLE]. */
    val status: BoomiStatus = BoomiStatus.IDLE,
    /** True while this bot message is still receiving streamed tokens. */
    val streaming: Boolean = false,
)

/**
 * Short Vietnamese label for one turn phase of the SSE `status` stream —
 * the same mapping the PWA uses for its Activity step feed (R9), so both
 * clients describe a step identically. Token phases carry no label.
 */
fun stepLabelFor(phase: String, detail: String?, obj: String?): String? {
    val tool = detail?.substringBefore(" · ")?.substringBefore(":")?.trim().orEmpty()
    return when (phase) {
        "thinking" -> "Đang suy nghĩ"
        "reasoning" -> "Đang lập luận"
        "tool_call" -> "Dùng công cụ $tool".trim()
        "searching" -> if (obj != null) "Tìm kiếm · $obj" else "Tìm kiếm"
        "tool_result" -> "Xong bước $tool".trim()
        "writing" -> "Đang viết trả lời"
        "done" -> "Hoàn tất"
        else -> null
    }
}

/**
 * Main chat screen: message list, typing indicator while the backend
 * responds, and an input row at the bottom.
 *
 * Replies STREAM for real (R4/Q2): when [sseClient] is present the turn
 * runs over `POST /api/chat` with `Accept: text/event-stream` on the
 * core's existing SSE wire — `status` events with phase "token" append
 * to the live bot message, and the terminal `message` event settles the
 * server's cleaned final text. Without an [sseClient] (previews) the
 * old whole-reply Retrofit call is the fallback. Turn phases are also
 * recorded into [turnSteps] for the Activity screen's step feed (R9).
 *
 * The server connection is probed up front via `GET /api/health`
 * (unauthenticated): while [ConnectionStatus.DISCONNECTED] the composer
 * is disabled and a banner with a retry button is shown instead of
 * letting the user send into the void. [activeBot] scopes the turn to
 * that roster bot (`bot_id` in the chat request); null chats the server
 * default. [onOpenBotList] opens the roster; when null no bot header is
 * shown. [initialConnectionStatus] only seeds the probe state
 * (previews/tests).
 */
@Composable
fun ChatScreen(
    api: BoomApiService,
    serverUrl: String,
    activeBot: BotInfo? = null,
    onOpenBotList: (() -> Unit)? = null,
    initialConnectionStatus: ConnectionStatus = ConnectionStatus.UNKNOWN,
    sseClient: BoomSseClient? = null,
    onOpenActivity: (() -> Unit)? = null,
    turnSteps: SnapshotStateList<String> = remember { mutableStateListOf() },
) {
    val messages = remember { mutableStateListOf<ChatMessage>() }
    var input by remember { mutableStateOf("") }
    var isLoading by remember { mutableStateOf(false) }
    // Index of the bot message currently receiving tokens (-1 = none),
    // plus whether any token has arrived yet (typing dots show until then).
    var streamingIndex by remember { mutableStateOf(-1) }
    var awaitingFirstToken by remember { mutableStateOf(false) }
    // The in-flight SSE call, so switching bots cancels the old turn's
    // stream instead of letting it write into the new transcript.
    var activeCall by remember { mutableStateOf<Call?>(null) }
    val scope = rememberCoroutineScope()
    val listState = rememberLazyListState()
    val haptics = LocalHapticFeedback.current
    val reducedMotion = isReducedMotion()

    // Connection probe: the only route under /api/ that needs no token, so it
    // tells "server reachable" apart from "chat needs auth" (HTTP 401).
    var connectionStatus by remember { mutableStateOf(initialConnectionStatus) }
    fun checkConnection() {
        connectionStatus = ConnectionStatus.CHECKING
        scope.launch {
            connectionStatus = when (safeCall { api.health() }) {
                is ApiResult.Success -> ConnectionStatus.CONNECTED
                is ApiResult.Failure -> ConnectionStatus.DISCONNECTED
            }
        }
    }
    LaunchedEffect(serverUrl) { checkConnection() }
    // Switching bot starts a fresh in-memory transcript: this client stores
    // no session_id, so the backend keeps no continuity for it — keeping
    // the old bot's messages would mislead.
    LaunchedEffect(activeBot?.id) {
        activeCall?.cancel()
        activeCall = null
        messages.clear()
        turnSteps.clear()
    }

    // Track whether the user is parked at the newest message (index 0 in
    // the reversed list). Auto-scroll below only fires while they are.
    var atBottom by remember { mutableStateOf(true) }
    LaunchedEffect(listState) {
        snapshotFlow {
            listState.firstVisibleItemIndex to listState.firstVisibleItemScrollOffset
        }.collect { (index, offset) ->
            atBottom = index == 0 && offset <= 4
        }
    }

    // Newest message sits at the bottom; keep it in view when the user is
    // already there, or when the new message is their own.
    LaunchedEffect(messages.size, messages.lastOrNull()?.text) {
        if (messages.isEmpty()) return@LaunchedEffect
        val lastIsOwn = messages.lastOrNull()?.isUser == true
        if (atBottom || lastIsOwn) {
            if (reducedMotion) {
                listState.scrollToItem(0)
            } else {
                listState.animateScrollToItem(0)
            }
        }
    }

    fun recordStep(phase: String, detail: String?, obj: String?) {
        val label = stepLabelFor(phase, detail, obj) ?: return
        if (turnSteps.lastOrNull() == label) return
        turnSteps.add(label)
        if (turnSteps.size > 60) turnSteps.removeRange(0, turnSteps.size - 60)
    }

    /** Streaming send over the core's SSE wire (R4). Falls back to the
     *  whole-reply call when no SSE client is wired. */
    fun sendMessage(rawText: String) {
        val text = rawText.trim()
        if (text.isBlank() || isLoading || connectionStatus != ConnectionStatus.CONNECTED) return
        haptics.performHapticFeedback(HapticFeedbackType.LongPress)
        input = ""
        messages.add(ChatMessage(text = text, isUser = true, timestamp = System.currentTimeMillis()))
        isLoading = true
        turnSteps.clear()

        if (sseClient == null) {
            scope.launch {
                when (val result = safeCall { api.chat(ChatRequest(message = text, botId = activeBot?.id)) }) {
                    is ApiResult.Success -> {
                        val reply = result.value.text ?: "Không có phản hồi"
                        messages.add(
                            ChatMessage(text = reply, isUser = false, timestamp = System.currentTimeMillis())
                        )
                    }
                    is ApiResult.Failure -> {
                        if (result.error is IOException) {
                            connectionStatus = ConnectionStatus.DISCONNECTED
                            input = text
                        }
                        messages.add(
                            ChatMessage(
                                text = chatErrorText(result),
                                isUser = false,
                                timestamp = System.currentTimeMillis(),
                                status = BoomiStatus.ERROR,
                            )
                        )
                    }
                }
                isLoading = false
            }
            return
        }

        // --- SSE path: tokens append to a live placeholder message. ---
        awaitingFirstToken = true
        val tokenBuf = StringBuilder()
        var finalText: String? = null
        var streamError: String? = null

        // Flush the token buffer into the message at ~20fps so bursts of
        // tokens grow the text continuously instead of per-token recompose.
        val flushJob = scope.launch {
            while (true) {
                delay(50)
                val idx = streamingIndex
                if (idx >= 0 && idx < messages.size) {
                    val snapshot = tokenBuf.toString()
                    if (messages[idx].text != snapshot) {
                        messages[idx] = messages[idx].copy(text = snapshot)
                    }
                }
                if (!isLoading) break
            }
        }

        activeCall = sseClient.streamChat(
            ChatRequest(message = text, botId = activeBot?.id),
            object : BoomSseClient.Listener {
                override fun onEvent(name: String, data: JSONObject) {
                    when (name) {
                        "status" -> {
                            val phase = data.optString("phase")
                            if (phase == "token") {
                                val chunk = data.optString("detail")
                                if (chunk.isNotEmpty()) {
                                    if (awaitingFirstToken) {
                                        awaitingFirstToken = false
                                        messages.add(
                                            ChatMessage(
                                                text = "",
                                                isUser = false,
                                                timestamp = System.currentTimeMillis(),
                                                streaming = true,
                                            )
                                        )
                                        streamingIndex = messages.lastIndex
                                    }
                                    tokenBuf.append(chunk)
                                }
                            } else if (phase != "reasoning_token") {
                                recordStep(
                                    phase,
                                    data.optString("detail").ifEmpty { null },
                                    data.optString("object").ifEmpty { null },
                                )
                            }
                        }
                        "message" -> finalText = data.optString("text")
                        "error" -> streamError = data.optString("error")
                    }
                }

                override fun onFailure(error: Throwable, httpCode: Int?) {
                    streamError = when (httpCode) {
                        401 -> "Lỗi 401: token chưa đúng hoặc đã thay đổi. Vào Cài đặt để nhập lại token."
                        429 -> "Boom đang bận (lượt khác đang chạy). Đợi vài giây rồi gửi lại."
                        503 -> "Brain chưa được cấu hình trên gateway (thiếu provider key?)."
                        null -> "Không kết nối được API. Kiểm tra địa chỉ máy chủ và mạng."
                        else -> "Lỗi gọi API (HTTP $httpCode)."
                    }
                    if (error is IOException && httpCode == null) {
                        connectionStatus = ConnectionStatus.DISCONNECTED
                    }
                }

                override fun onClosed() {
                    scope.launch {
                        flushJob.cancel()
                        val reply = finalText ?: tokenBuf.toString()
                        val idx = streamingIndex
                        when {
                            idx >= 0 && idx < messages.size -> {
                                messages[idx] = messages[idx].copy(
                                    text = reply.ifEmpty { "(trống)" },
                                    streaming = false,
                                )
                            }
                            streamError == null -> messages.add(
                                ChatMessage(
                                    text = reply.ifEmpty { "(trống)" },
                                    isUser = false,
                                    timestamp = System.currentTimeMillis(),
                                )
                            )
                        }
                        if (streamError != null && reply.isEmpty()) {
                            messages.add(
                                ChatMessage(
                                    text = streamError!!,
                                    isUser = false,
                                    timestamp = System.currentTimeMillis(),
                                    status = BoomiStatus.ERROR,
                                )
                            )
                        }
                        if (streamError == null) recordStep("done", null, null)
                        streamingIndex = -1
                        awaitingFirstToken = false
                        activeCall = null
                        isLoading = false
                    }
                }
            },
        )
    }

    // Send button polish: scale + tint animate on enable/disable.
    val canSend = input.isNotBlank() && !isLoading && connectionStatus == ConnectionStatus.CONNECTED
    val sendScale by animateFloatAsState(
        targetValue = if (canSend) 1f else 0.9f,
        animationSpec = motionSpec(
            tween(durationMillis = BoomMotion.Press, easing = BoomEasing.Standard),
        ),
        label = "sendButtonScale",
    )
    val sendTint by animateColorAsState(
        targetValue = if (canSend) {
            MaterialTheme.colorScheme.onPrimary
        } else {
            MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f)
        },
        animationSpec = motionSpec(
            tween(durationMillis = BoomMotion.EnterSm, easing = BoomEasing.Standard),
        ),
        label = "sendButtonTint",
    )

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp),
    ) {
        // Who this chat is with. Shown only when the roster can be opened.
        if (onOpenBotList != null) {
            ActiveBotHeader(
                activeBot = activeBot,
                onOpenBotList = onOpenBotList,
                onOpenActivity = onOpenActivity,
            )
        }

        if (messages.isEmpty() && !isLoading) {
            // Animated empty state; tapping a suggestion sends it straight away.
            ChatEmptyState(
                serverUrl = serverUrl,
                onSuggestionClick = { sendMessage(it) },
                connectionStatus = connectionStatus,
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
            )
        } else {
            LazyColumn(
                state = listState,
                reverseLayout = true,
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                // With reverseLayout, index 0 sits at the bottom: the typing
                // indicator goes first so it hugs the newest message, then
                // messages newest-first. Typing dots show only until the
                // first streamed token lands (M7 crossfade to the answer).
                item(key = "typing") {
                    AnimatedVisibility(
                        visible = isLoading && awaitingFirstToken,
                        enter = fadeIn(
                            animationSpec = tween(
                                durationMillis = BoomMotion.EnterSm,
                                easing = BoomEasing.Standard,
                            ),
                        ) + expandVertically(
                            animationSpec = tween(
                                durationMillis = BoomMotion.Enter,
                                easing = BoomEasing.Standard,
                            ),
                        ),
                        exit = fadeOut(
                            animationSpec = tween(
                                durationMillis = BoomMotion.ExitSm,
                                easing = BoomEasing.Exit,
                            ),
                        ) + shrinkVertically(
                            animationSpec = tween(
                                durationMillis = BoomMotion.ExitSm,
                                easing = BoomEasing.Exit,
                            ),
                        ),
                    ) {
                        TypingIndicatorBubble(bot = activeBot)
                    }
                }
                items(messages.asReversed(), key = { it.timestamp }) { message ->
                    // Each new bubble rises 24dp and fades in over the shared
                    // 250ms entrance token.
                    val risePx = with(LocalDensity.current) { 24.dp.roundToPx() }
                    var itemVisible by rememberSaveable { mutableStateOf(false) }
                    LaunchedEffect(Unit) { itemVisible = true }
                    AnimatedVisibility(
                        visible = itemVisible,
                        enter = if (reducedMotion) {
                            fadeIn(
                                animationSpec = tween(
                                    durationMillis = BoomMotion.EnterSm,
                                    easing = LinearEasing,
                                ),
                            )
                        } else {
                            slideInVertically(
                                animationSpec = tween(
                                    durationMillis = BoomMotion.Enter,
                                    easing = BoomEasing.Standard,
                                ),
                                initialOffsetY = { risePx },
                            ) + fadeIn(
                                animationSpec = tween(
                                    durationMillis = BoomMotion.Enter,
                                    easing = BoomEasing.Standard,
                                ),
                            )
                        },
                    ) {
                        MessageBubble(message, bot = activeBot)
                    }
                }
            }
        }

        // Offline banner: shown instead of letting a send fail.
        AnimatedVisibility(visible = connectionStatus == ConnectionStatus.DISCONNECTED) {
            DisconnectedBanner(
                serverUrl = serverUrl,
                onRetry = { checkConnection() },
            )
        }

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 8.dp),
            verticalAlignment = Alignment.Bottom,
        ) {
            // Grok-style composer pill: filled --surface-2 (#1a1a1a), no
            // outline — the field reads as one pill on the black canvas.
            // Multi-line (R8): grows to 5 lines instead of singleLine.
            TextField(
                value = input,
                onValueChange = { input = it },
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 48.dp, max = 132.dp),
                placeholder = { Text("Nhắn cho ${activeBot?.name ?: "Boom"}…") },
                shape = RoundedCornerShape(24.dp),
                singleLine = false,
                maxLines = 5,
                enabled = !isLoading && connectionStatus != ConnectionStatus.DISCONNECTED,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                keyboardActions = KeyboardActions(onDone = { sendMessage(input) }),
                colors = TextFieldDefaults.colors(
                    focusedContainerColor = MaterialTheme.colorScheme.surfaceVariant,
                    unfocusedContainerColor = MaterialTheme.colorScheme.surfaceVariant,
                    disabledContainerColor = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.6f),
                    focusedIndicatorColor = Color.Transparent,
                    unfocusedIndicatorColor = Color.Transparent,
                    disabledIndicatorColor = Color.Transparent,
                    cursorColor = MaterialTheme.colorScheme.onSurface,
                ),
            )
            // Grok-style send: a filled white circle (dark arrow) when the
            // turn can go out, a bare dimmed arrow otherwise.
            IconButton(
                onClick = { sendMessage(input) },
                enabled = canSend,
                modifier = Modifier
                    .size(48.dp)
                    .graphicsLayer {
                        scaleX = sendScale
                        scaleY = sendScale
                    },
            ) {
                Box(
                    modifier = Modifier
                        .size(40.dp)
                        .clip(CircleShape)
                        .background(
                            if (canSend) MaterialTheme.colorScheme.primary
                            else Color.Transparent
                        ),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Filled.Send,
                        contentDescription = "Gửi tin nhắn",
                        tint = sendTint,
                    )
                }
            }
        }
    }
}

@Composable
private fun MessageBubble(message: ChatMessage, bot: BotInfo? = null) {
    val timeFormat = remember { SimpleDateFormat("HH:mm", Locale.getDefault()) }
    // Mobile-only user bubble: white/black in dark theme (matching the
    // PWA); light theme keeps the shared primaryContainer tokens.
    val darkTheme = isSystemInDarkTheme()
    if (message.isUser) {
        // User: white bubble, radius 20 with a 6dp tail corner, max 78%
        // width; the time sits UNDER the bubble (STUDY §4.3), not in it.
        val bubbleShape = RoundedCornerShape(
            topStart = 20.dp,
            topEnd = 20.dp,
            bottomStart = 20.dp,
            bottomEnd = 6.dp,
        )
        Column(
            modifier = Modifier.fillMaxWidth(),
            horizontalAlignment = Alignment.End,
        ) {
            Column(
                modifier = Modifier
                    .widthIn(max = 300.dp)
                    .shadow(elevation = 3.dp, shape = bubbleShape)
                    .clip(bubbleShape)
                    .background(
                        if (darkTheme) BoomBubbleUser
                        else MaterialTheme.colorScheme.primaryContainer
                    )
                    .padding(horizontal = 14.dp, vertical = 10.dp),
            ) {
                Text(
                    text = message.text,
                    style = MaterialTheme.typography.bodyLarge,
                    color = if (darkTheme) BoomBubbleUserInk
                    else MaterialTheme.colorScheme.onPrimaryContainer,
                )
            }
            Text(
                text = timeFormat.format(Date(message.timestamp)),
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.6f),
                modifier = Modifier.padding(top = 4.dp, end = 2.dp),
            )
        }
        return
    }
    // Bot (Q1): NO bubble — the bot's avatar (28dp) plus a plain-text
    // markdown column at the chat body size, like the PWA.
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.Start,
        verticalAlignment = Alignment.Top,
    ) {
        BotAvatar(
            botId = bot?.id ?: "boomi",
            size = 28.dp,
            status = if (message.status == BoomiStatus.THINKING || message.streaming) {
                BotAvatarStatus.THINKING
            } else {
                BotAvatarStatus.IDLE
            },
            variantName = bot?.avatarVariant,
            colorHex = bot?.avatarColor,
        )
        Spacer(Modifier.width(10.dp))
        MarkdownText(
            text = message.text,
            streaming = message.streaming,
            modifier = Modifier.weight(1f),
        )
    }
}

/** One typing-indicator dot; [pulse] 0..1 drives its scale and alpha. */
@Composable
private fun TypingDot(pulse: Float) {
    val dotScale = 0.7f + 0.3f * pulse
    Box(
        modifier = Modifier
            .size(8.dp)
            .graphicsLayer {
                scaleX = dotScale
                scaleY = dotScale
            }
            .clip(CircleShape)
            .background(
                MaterialTheme.colorScheme.onSurfaceVariant.copy(
                    alpha = 0.25f + 0.75f * pulse
                )
            ),
    )
}

@Composable
private fun TypingIndicatorBubble(bot: BotInfo? = null) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.Start,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // The active bot pulses while thinking. No bubble behind the
        // dots — bot content has no bubble anymore (Q1).
        BotAvatar(
            botId = bot?.id ?: "boomi",
            size = 28.dp,
            status = BotAvatarStatus.THINKING,
            variantName = bot?.avatarVariant,
            colorHex = bot?.avatarColor,
        )
        Spacer(Modifier.width(10.dp))
        Row(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
            modifier = Modifier.padding(vertical = 10.dp),
        ) {
            if (isReducedMotion()) {
                // Reduced motion: the dots sit still at mid-pulse.
                repeat(3) { TypingDot(pulse = 0.5f) }
            } else {
                val transition = rememberInfiniteTransition(label = "typing-dots")
                repeat(3) { index ->
                    // Each dot swells and brightens in a staggered wave.
                    val pulse by transition.animateFloat(
                        initialValue = 0f,
                        targetValue = 1f,
                        animationSpec = infiniteRepeatable(
                            animation = tween(
                                durationMillis = 600,
                                delayMillis = index * 200,
                                easing = BoomEasing.Standard,
                            ),
                            repeatMode = RepeatMode.Reverse,
                        ),
                        label = "dot-$index",
                    )
                    TypingDot(pulse = pulse)
                }
            }
        }
    }
}

/**
 * Row naming the bot this chat is scoped to. The whole header (avatar +
 * name) is the way back to the roster — there is no separate switch-bot
 * button. The monitor icon at the right opens the bot's Activity screen
 * (R9: live browser view + step feed).
 */
@Composable
private fun ActiveBotHeader(
    activeBot: BotInfo?,
    onOpenBotList: () -> Unit,
    onOpenActivity: (() -> Unit)? = null,
) {
    // Flat header on the black canvas, closed by a 9% hairline divider.
    Column(modifier = Modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(
                modifier = Modifier
                    .weight(1f)
                    .clickable(onClick = onOpenBotList),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                BotAvatar(
                    botId = activeBot?.id ?: "boomi",
                    size = 36.dp,
                    variantName = activeBot?.avatarVariant,
                    colorHex = activeBot?.avatarColor,
                )
                Spacer(Modifier.width(8.dp))
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = activeBot?.name ?: "Chat chung",
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = activeBot?.description?.takeIf { it.isNotBlank() }
                            ?: "Bot mặc định của máy chủ",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            if (onOpenActivity != null) {
                IconButton(onClick = onOpenActivity) {
                    Icon(
                        imageVector = Icons.Filled.DesktopWindows,
                        contentDescription = "Hoạt động của bot",
                        tint = MaterialTheme.colorScheme.onSurface,
                    )
                }
            }
        }
        HorizontalDivider(
            color = MaterialTheme.colorScheme.outlineVariant,
            thickness = 1.dp,
            modifier = Modifier.padding(top = 4.dp),
        )
    }
}

/** Offline banner: a raised --surface-3 card with a 9% border and red
 *  title — the old M3 errorContainer pink sat outside the Grok palette. */
@Composable
private fun DisconnectedBanner(
    serverUrl: String,
    onRetry: () -> Unit,
) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 8.dp),
        shape = RoundedCornerShape(16.dp),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = "Chưa kết nối tới máy chủ Boom",
                    style = MaterialTheme.typography.titleSmall,
                    color = MaterialTheme.colorScheme.error,
                )
                Text(
                    text = serverUrl,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Spacer(Modifier.width(8.dp))
            Button(
                onClick = onRetry,
                modifier = Modifier.heightIn(min = 48.dp),
            ) {
                Text("Thử lại")
            }
        }
    }
}

/** User-facing text for a failed chat turn. A 401 is an auth problem
 *  (the saved token is wrong or stale), not a dead server — say so plainly. */
private fun chatErrorText(result: ApiResult.Failure): String {
    val code = (result.error as? HttpException)?.code()
    return when (code) {
        401 -> "Lỗi 401: token chưa đúng hoặc đã thay đổi. Vào Cài đặt để nhập lại token."
        404 -> "Lỗi 404: không tìm thấy bot đã chọn. Thử chọn lại bot trong danh sách."
        else -> "Lỗi: ${result.message}"
    }
}

/** Preview-only stand-in for [BoomApiService]; never used at runtime. */
private class PreviewBoomApi(private val healthy: Boolean) : BoomApiService {
    override suspend fun health(): HealthResponse {
        if (!healthy) throw IOException("Không tới được máy chủ")
        return HealthResponse(status = "ok", model = "claude-sonnet-4-6", version = "0.4.3")
    }

    override suspend fun chat(req: ChatRequest): ChatResponse =
        ChatResponse(reply = "Xin chào!")

    override suspend fun providers(): ProvidersResponse = ProvidersResponse()

    override suspend fun saveProvider(req: ProviderConfigRequest): Map<String, Any> = emptyMap()

    override suspend fun bots(): BotsResponse = BotsResponse()
}

@Preview(showBackground = true)
@Composable
private fun ChatScreenPreview() {
    BoomTheme(darkTheme = true) {
        ChatScreen(
            api = PreviewBoomApi(healthy = true),
            serverUrl = "http://192.168.1.10:18080",
            activeBot = BotInfo(
                id = "boomi",
                name = "Boomi",
                description = "Bot chính",
                isActive = true,
            ),
            onOpenBotList = {},
            initialConnectionStatus = ConnectionStatus.CONNECTED,
        )
    }
}

@Preview(showBackground = true)
@Composable
private fun ChatScreenDisconnectedPreview() {
    BoomTheme(darkTheme = true) {
        ChatScreen(
            api = PreviewBoomApi(healthy = false),
            serverUrl = "http://192.168.1.10:18080",
            activeBot = null,
            onOpenBotList = {},
            initialConnectionStatus = ConnectionStatus.DISCONNECTED,
        )
    }
}
