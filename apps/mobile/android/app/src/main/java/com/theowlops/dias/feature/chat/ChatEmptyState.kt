package com.theowlops.dias.feature.chat

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.slideInVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.CalendarMonth
import androidx.compose.material.icons.outlined.Code
import androidx.compose.material.icons.outlined.MailOutline
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SuggestionChip
import androidx.compose.material3.SuggestionChipDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalInspectionMode
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import com.theowlops.dias.core.ui.components.BotAvatar
import com.theowlops.dias.core.ui.motion.DiasEasing
import com.theowlops.dias.core.ui.motion.DiasMotion
import com.theowlops.dias.core.ui.motion.isReducedMotion
import com.theowlops.dias.core.ui.motion.motionSpec
import com.theowlops.dias.core.ui.theme.DiasSuccess
import com.theowlops.dias.core.ui.theme.DiasTheme
import com.theowlops.dias.core.ui.theme.DiasWorking
import com.theowlops.dias.data.ConnectionStatus

/** Khoảng stagger giữa các item khi entrance. */
private const val STAGGER_MS = 80

private data class Suggestion(val text: String, val icon: ImageVector)

private val SUGGESTIONS = listOf(
    Suggestion("Lên kế hoạch hôm nay", Icons.Outlined.CalendarMonth),
    Suggestion("Giải thích code", Icons.Outlined.Code),
    Suggestion("Viết email", Icons.Outlined.MailOutline),
)

/**
 * Empty state có hồn cho màn hình chat: Diasi chào user thay vì màn hình trống.
 *
 * Entrance: fade in + trượt lên, stagger 80ms giữa các cụm.
 * Self-contained — ChatScreen chỉ cần gọi composable này, không cần biết chi tiết bên trong.
 *
 * [onSuggestionClick] fires when a suggestion chip is tapped; ChatScreen
 * wires it to send the suggestion immediately. [connectionStatus] drives the
 * server line — it must reflect the real `GET /api/health` probe, never a
 * hardcoded "connected".
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ChatEmptyState(
    serverUrl: String,
    onSuggestionClick: (String) -> Unit,
    modifier: Modifier = Modifier,
    connectionStatus: ConnectionStatus = ConnectionStatus.UNKNOWN,
) {
    // Trong preview (inspection mode) hiện luôn trạng thái cuối để dễ xem.
    val inPreview = LocalInspectionMode.current
    var entered by remember { mutableStateOf(inPreview) }
    LaunchedEffect(Unit) {
        if (!inPreview) entered = true
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        // 1. Avatar Diasi 72dp: fade in + spring nhẹ khi hiện ra (không bounce).
        AnimatedVisibility(
            visible = entered,
            enter = fadeIn(
                animationSpec = tween(
                    durationMillis = DiasMotion.Reveal,
                    easing = DiasEasing.Standard,
                ),
            ),
        ) {
            EnteringAvatar()
        }

        Spacer(Modifier.height(20.dp))

        // 2. Tiêu đề chào.
        EntranceItem(visible = entered, delayMillis = STAGGER_MS) {
            Text(
                text = "Dias đây, anh cần gì?",
                style = MaterialTheme.typography.headlineSmall,
                fontWeight = FontWeight.Bold,
                color = MaterialTheme.colorScheme.onSurface,
                textAlign = TextAlign.Center,
            )
        }

        Spacer(Modifier.height(8.dp))

        // 3. Dòng trạng thái server — phản ánh probe /api/health thật.
        EntranceItem(visible = entered, delayMillis = STAGGER_MS * 2) {
            ServerStatusLine(serverUrl = serverUrl, connectionStatus = connectionStatus)
        }

        Spacer(Modifier.height(24.dp))

        // 4. Suggestion chips, stagger từng chip.
        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterHorizontally),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            SUGGESTIONS.forEachIndexed { index, suggestion ->
                EntranceItem(
                    visible = entered,
                    delayMillis = STAGGER_MS * 3 + index * STAGGER_MS,
                ) {
                    PressableSuggestionChip(
                        suggestion = suggestion,
                        onClick = { onSuggestionClick(suggestion.text) },
                    )
                }
            }
        }
    }
}

/**
 * Wrapper entrance chung: fade in + trượt lên với delay stagger, dùng
 * token Reveal (250ms) của desktop. Reduced motion: chỉ fade, không trượt.
 */
@Composable
private fun EntranceItem(
    visible: Boolean,
    delayMillis: Int,
    content: @Composable () -> Unit,
) {
    AnimatedVisibility(
        visible = visible,
        enter = if (isReducedMotion()) {
            fadeIn(
                animationSpec = tween(
                    durationMillis = DiasMotion.EnterSm,
                    delayMillis = delayMillis,
                    easing = LinearEasing,
                ),
            )
        } else {
            fadeIn(
                animationSpec = tween(
                    durationMillis = DiasMotion.Reveal,
                    delayMillis = delayMillis,
                    easing = DiasEasing.Standard,
                ),
            ) + slideInVertically(
                animationSpec = tween(
                    durationMillis = DiasMotion.Reveal,
                    delayMillis = delayMillis,
                    easing = DiasEasing.Standard,
                ),
                // Bắt đầu từ nửa chiều cao bên dưới, trượt nhẹ lên.
                initialOffsetY = { it / 2 },
            )
        },
    ) {
        content()
    }
}

/**
 * Avatar Diasi hiện ra bằng spring không nảy (panel spring, bounce 0 —
 * thay cho keyframes bounce cũ, ngược ngôn ngữ chuyển động của desktop
 * và quy tắc không-bounce của avatar), sau đó float nhẹ nhàng vô hạn
 * cho có hồn. Reduced motion: đứng yên hoàn toàn.
 */
@Composable
private fun EnteringAvatar() {
    val reduced = isReducedMotion()
    val entranceOffset = remember { Animatable(if (reduced) 0f else 24f) }
    LaunchedEffect(Unit) {
        if (!reduced) {
            entranceOffset.animateTo(
                targetValue = 0f,
                animationSpec = DiasEasing.springPanel(),
            )
        }
    }

    // Float vô hạn — tắt hẳn khi reduced motion.
    val floatOffset = if (reduced) {
        0f
    } else {
        val transition = rememberInfiniteTransition(label = "avatar-float")
        val offset by transition.animateFloat(
            initialValue = -4f,
            targetValue = 4f,
            animationSpec = infiniteRepeatable(
                animation = tween(durationMillis = 2400, easing = DiasEasing.Standard),
                repeatMode = RepeatMode.Reverse,
            ),
            label = "avatar-float-y",
        )
        offset
    }

    BotAvatar(
        botId = "diasi",
        size = 72.dp,
        modifier = Modifier.graphicsLayer {
            translationY = entranceOffset.value + floatOffset
        },
    )
}

/** Dòng nhỏ hiện trạng thái máy chủ theo probe /api/health thật.
 *  Không bao giờ khẳng định "đã kết nối" khi chưa probe xong. */
@Composable
private fun ServerStatusLine(serverUrl: String, connectionStatus: ConnectionStatus) {
    val (dotColor, text) = when (connectionStatus) {
        ConnectionStatus.CONNECTED ->
            DiasSuccess to "Đã kết nối tới $serverUrl"
        ConnectionStatus.DISCONNECTED ->
            MaterialTheme.colorScheme.error to "Chưa kết nối tới máy chủ Dias"
        ConnectionStatus.CHECKING ->
            DiasWorking to "Đang kiểm tra kết nối…"
        ConnectionStatus.UNKNOWN ->
            MaterialTheme.colorScheme.onSurfaceVariant to "Chưa kiểm tra kết nối"
    }
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(
            modifier = Modifier
                .size(8.dp)
                .clip(CircleShape)
                .background(dotColor),
        )
        Text(
            text = text,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
    }
}

/** Suggestion chip with animation scale when pressed. Chiều cao chạm tối thiểu
 *  48dp để dùng được một tay — chip mặc định của Material3 chỉ cao 32dp.
 *  Filled --surface-2 with a 9% border, so the chips read as Grok pills
 *  instead of the default transparent M3 outline chips. */
@Composable
private fun PressableSuggestionChip(
    suggestion: Suggestion,
    onClick: () -> Unit,
) {
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed) 0.93f else 1f,
        animationSpec = motionSpec(DiasEasing.springPanel()),
        label = "chip-press-scale",
    )
    SuggestionChip(
        onClick = onClick,
        label = { Text(suggestion.text) },
        icon = {
            Icon(
                imageVector = suggestion.icon,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
            )
        },
        colors = SuggestionChipDefaults.suggestionChipColors(
            containerColor = MaterialTheme.colorScheme.surfaceVariant,
            labelColor = MaterialTheme.colorScheme.onSurface,
            iconContentColor = MaterialTheme.colorScheme.onSurfaceVariant,
        ),
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        interactionSource = interactionSource,
        modifier = Modifier
            .heightIn(min = 48.dp)
            .graphicsLayer {
                scaleX = scale
                scaleY = scale
            },
    )
}

@Preview(showBackground = true)
@Composable
private fun ChatEmptyStatePreview() {
    // DiasTheme, not the bare MaterialTheme: the old preview rendered the
    // default purple M3 palette, hiding the real dark look.
    DiasTheme(darkTheme = true) {
        ChatEmptyState(
            serverUrl = "http://192.168.1.10:18080",
            onSuggestionClick = {},
            connectionStatus = ConnectionStatus.CONNECTED,
        )
    }
}

@Preview(showBackground = true)
@Composable
private fun ChatEmptyStateDisconnectedPreview() {
    DiasTheme(darkTheme = true) {
        ChatEmptyState(
            serverUrl = "http://192.168.1.10:18080",
            onSuggestionClick = {},
            connectionStatus = ConnectionStatus.DISCONNECTED,
        )
    }
}
