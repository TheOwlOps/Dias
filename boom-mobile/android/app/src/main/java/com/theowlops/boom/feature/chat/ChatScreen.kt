package com.theowlops.boom.feature.chat

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.FastOutSlowInEasing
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
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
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
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import com.theowlops.boom.api.ApiResult
import com.theowlops.boom.api.BoomApiService
import com.theowlops.boom.api.ChatRequest
import com.theowlops.boom.api.safeCall
import com.theowlops.boom.core.ui.components.BotAvatar
import com.theowlops.boom.core.ui.components.BotAvatarStatus
import com.theowlops.boom.core.ui.components.BoomiStatus
import kotlinx.coroutines.launch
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
)

/**
 * Main chat screen: message list with bubbles, typing indicator while the
 * backend responds, and an input row at the bottom.
 */
@Composable
fun ChatScreen(api: BoomApiService, serverUrl: String) {
    val messages = remember { mutableStateListOf<ChatMessage>() }
    var input by remember { mutableStateOf("") }
    var isLoading by remember { mutableStateOf(false) }
    var inputFocused by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val listState = rememberLazyListState()
    val haptics = LocalHapticFeedback.current

    // Newest message sits at the bottom; keep it in view.
    LaunchedEffect(messages.size) {
        if (messages.isNotEmpty()) {
            listState.animateScrollToItem(0)
        }
    }

    fun sendMessage() {
        val text = input.trim()
        if (text.isBlank() || isLoading) return
        haptics.performHapticFeedback(HapticFeedbackType.LongPress)
        input = ""
        messages.add(ChatMessage(text = text, isUser = true, timestamp = System.currentTimeMillis()))
        isLoading = true
        scope.launch {
            when (val result = safeCall { api.chat(ChatRequest(message = text)) }) {
                is ApiResult.Success -> {
                    val reply = result.value.text ?: "No response"
                    messages.add(
                        ChatMessage(text = reply, isUser = false, timestamp = System.currentTimeMillis())
                    )
                }
                is ApiResult.Failure -> {
                    messages.add(
                        ChatMessage(
                            text = "Error: ${result.message}",
                            isUser = false,
                            timestamp = System.currentTimeMillis(),
                            status = BoomiStatus.ERROR,
                        )
                    )
                }
            }
            isLoading = false
        }
    }

    // Send button polish: scale + tint animate on enable/disable.
    val canSend = input.isNotBlank() && !isLoading
    val sendScale by animateFloatAsState(
        targetValue = if (canSend) 1f else 0.9f,
        animationSpec = tween(durationMillis = 150),
        label = "sendButtonScale",
    )
    val sendTint by animateColorAsState(
        targetValue = if (canSend) {
            MaterialTheme.colorScheme.primary
        } else {
            MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f)
        },
        animationSpec = tween(durationMillis = 150),
        label = "sendButtonTint",
    )

    // Input border glows smoothly when focused.
    val inputBorderColor by animateColorAsState(
        targetValue = if (inputFocused) {
            MaterialTheme.colorScheme.primary
        } else {
            MaterialTheme.colorScheme.outlineVariant
        },
        animationSpec = tween(durationMillis = 200),
        label = "inputBorderColor",
    )

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = 12.dp),
    ) {
        if (messages.isEmpty() && !isLoading) {
            // Animated empty state with suggestion chips; tapping a chip fills the input.
            ChatEmptyState(
                serverUrl = serverUrl,
                onSuggestionClick = { input = it },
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
                // messages newest-first.
                item(key = "typing") {
                    AnimatedVisibility(
                        visible = isLoading,
                        enter = fadeIn(animationSpec = tween(durationMillis = 200)) +
                            expandVertically(animationSpec = tween(durationMillis = 200)),
                        exit = fadeOut(animationSpec = tween(durationMillis = 200)) +
                            shrinkVertically(animationSpec = tween(durationMillis = 200)),
                    ) {
                        TypingIndicatorBubble()
                    }
                }
                items(messages.asReversed(), key = { it.timestamp }) { message ->
                    // Each new bubble rises 24dp and fades in over 250ms.
                    // rememberSaveable keeps the animation from replaying on scroll.
                    var itemVisible by rememberSaveable { mutableStateOf(false) }
                    LaunchedEffect(Unit) { itemVisible = true }
                    AnimatedVisibility(
                        visible = itemVisible,
                        enter = slideInVertically(
                            animationSpec = tween(
                                durationMillis = 250,
                                easing = FastOutSlowInEasing,
                            ),
                            initialOffsetY = { 24.dp.roundToPx() },
                        ) + fadeIn(
                            animationSpec = tween(
                                durationMillis = 250,
                                easing = FastOutSlowInEasing,
                            ),
                        ),
                    ) {
                        MessageBubble(message)
                    }
                }
            }
        }

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedTextField(
                value = input,
                onValueChange = { input = it },
                modifier = Modifier
                    .weight(1f)
                    .onFocusChanged { inputFocused = it.isFocused },
                placeholder = { Text("Type a message…") },
                shape = RoundedCornerShape(24.dp),
                singleLine = true,
                enabled = !isLoading,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                keyboardActions = KeyboardActions(onDone = { sendMessage() }),
                colors = OutlinedTextFieldDefaults.colors(
                    focusedBorderColor = inputBorderColor,
                    unfocusedBorderColor = inputBorderColor,
                ),
            )
            IconButton(
                onClick = { sendMessage() },
                enabled = canSend,
                modifier = Modifier.graphicsLayer {
                    scaleX = sendScale
                    scaleY = sendScale
                },
            ) {
                Icon(
                    imageVector = Icons.Filled.Send,
                    contentDescription = "Send message",
                    tint = sendTint,
                )
            }
        }
    }
}

@Composable
private fun MessageBubble(message: ChatMessage) {
    val timeFormat = remember { SimpleDateFormat("HH:mm", Locale.getDefault()) }
    val bubbleShape = RoundedCornerShape(
        topStart = 20.dp,
        topEnd = 20.dp,
        bottomStart = if (message.isUser) 20.dp else 6.dp,
        bottomEnd = if (message.isUser) 6.dp else 20.dp,
    )
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = if (message.isUser) Arrangement.End else Arrangement.Start,
    ) {
        // Boomi's avatar leads every bot message.
        if (!message.isUser) {
            BotAvatar(botId = "boomi", size = 36.dp, status = if (message.status == BoomiStatus.THINKING) BotAvatarStatus.THINKING else BotAvatarStatus.IDLE)
            Spacer(Modifier.width(8.dp))
        }
        Column(
            modifier = Modifier
                .widthIn(max = 300.dp)
                .shadow(
                    elevation = if (message.isUser) 3.dp else 0.dp,
                    shape = bubbleShape,
                )
                .clip(bubbleShape)
                .background(
                    if (message.isUser) {
                        MaterialTheme.colorScheme.primaryContainer
                    } else {
                        MaterialTheme.colorScheme.surfaceVariant
                    }
                )
                .padding(horizontal = 12.dp, vertical = 8.dp),
        ) {
            Text(
                text = message.text,
                style = MaterialTheme.typography.bodyMedium,
                color = if (message.isUser) {
                    MaterialTheme.colorScheme.onPrimaryContainer
                } else {
                    MaterialTheme.colorScheme.onSurfaceVariant
                },
            )
            Spacer(modifier = Modifier.size(4.dp))
            Text(
                text = timeFormat.format(Date(message.timestamp)),
                style = MaterialTheme.typography.labelSmall,
                color = if (message.isUser) {
                    MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.6f)
                } else {
                    MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.6f)
                },
                modifier = Modifier.align(Alignment.End),
            )
        }
    }
}

@Composable
private fun TypingIndicatorBubble() {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.Start,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // Boomi pulses while thinking.
        BotAvatar(botId = "boomi", size = 36.dp, status = BotAvatarStatus.THINKING)
        Spacer(Modifier.width(8.dp))
        Row(
            modifier = Modifier
                .clip(RoundedCornerShape(20.dp))
                .background(MaterialTheme.colorScheme.surfaceVariant)
                .padding(horizontal = 16.dp, vertical = 12.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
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
                            easing = FastOutSlowInEasing,
                        ),
                        repeatMode = RepeatMode.Reverse,
                    ),
                    label = "dot-$index",
                )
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
        }
    }
}
