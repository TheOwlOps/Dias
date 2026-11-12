package com.theowlops.boom.feature.chat

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.keyframes
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.slideInVertically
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
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import com.theowlops.boom.core.ui.components.BotAvatar

/** Khoảng stagger giữa các item khi entrance. */
private const val STAGGER_MS = 80

private data class Suggestion(val text: String, val icon: ImageVector)

private val SUGGESTIONS = listOf(
    Suggestion("Lên kế hoạch hôm nay", Icons.Outlined.CalendarMonth),
    Suggestion("Giải thích code", Icons.Outlined.Code),
    Suggestion("Viết email", Icons.Outlined.MailOutline),
)

/**
 * Empty state có hồn cho màn hình chat: Boomi chào user thay vì màn hình trống.
 *
 * Entrance: fade in + trượt lên, stagger 80ms giữa các cụm.
 * Self-contained — ChatScreen chỉ cần gọi composable này, không cần biết chi tiết bên trong.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ChatEmptyState(
    serverUrl: String,
    onSuggestionClick: (String) -> Unit,
    modifier: Modifier = Modifier,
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
        // 1. Avatar Boomi 72dp: fade in + bounce nhẹ khi hiện ra.
        AnimatedVisibility(
            visible = entered,
            enter = fadeIn(
                animationSpec = tween(durationMillis = 400, easing = FastOutSlowInEasing),
            ),
        ) {
            BouncingAvatar()
        }

        Spacer(Modifier.height(20.dp))

        // 2. Tiêu đề chào.
        EntranceItem(visible = entered, delayMillis = STAGGER_MS) {
            Text(
                text = "Boom đây, anh cần gì?",
                style = MaterialTheme.typography.headlineSmall,
                color = MaterialTheme.colorScheme.onSurface,
                textAlign = TextAlign.Center,
            )
        }

        Spacer(Modifier.height(8.dp))

        // 3. Dòng trạng thái server đang kết nối.
        EntranceItem(visible = entered, delayMillis = STAGGER_MS * 2) {
            ServerStatusLine(serverUrl = serverUrl)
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

/** Wrapper entrance chung: fade in + trượt lên với delay stagger. */
@Composable
private fun EntranceItem(
    visible: Boolean,
    delayMillis: Int,
    content: @Composable () -> Unit,
) {
    AnimatedVisibility(
        visible = visible,
        enter = fadeIn(
            animationSpec = tween(
                durationMillis = 450,
                delayMillis = delayMillis,
                easing = FastOutSlowInEasing,
            ),
        ) + slideInVertically(
            animationSpec = tween(
                durationMillis = 450,
                delayMillis = delayMillis,
                easing = FastOutSlowInEasing,
            ),
            // Bắt đầu từ nửa chiều cao bên dưới, trượt nhẹ lên.
            initialOffsetY = { it / 2 },
        ),
    ) {
        content()
    }
}

/**
 * Avatar Boomi bounce một lần khi hiện ra (keyframes), sau đó float
 * nhẹ nhàng vô hạn cho có hồn.
 */
@Composable
private fun BouncingAvatar() {
    val bounceOffset = remember { Animatable(28f) }
    var bounceDone by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) {
        bounceOffset.animateTo(
            targetValue = 0f,
            animationSpec = keyframes {
                durationMillis = 750
                28f at 0
                -10f at 300 with FastOutSlowInEasing
                0f at 480 with FastOutSlowInEasing
                5f at 600
                0f at 750
            },
        )
        bounceDone = true
    }

    // Float vô hạn sau khi bounce xong — tránh giật khi đang bounce.
    val floatOffset = if (bounceDone) {
        val transition = rememberInfiniteTransition(label = "avatar-float")
        val offset by transition.animateFloat(
            initialValue = -4f,
            targetValue = 4f,
            animationSpec = infiniteRepeatable(
                animation = tween(durationMillis = 2400, easing = FastOutSlowInEasing),
                repeatMode = RepeatMode.Reverse,
            ),
            label = "avatar-float-y",
        )
        offset
    } else {
        0f
    }

    BotAvatar(
        botId = "boomi",
        size = 72.dp,
        modifier = Modifier.graphicsLayer {
            translationY = bounceOffset.value + floatOffset
        },
    )
}

/** Dòng nhỏ hiện server đang kết nối, kèm chấm trạng thái. */
@Composable
private fun ServerStatusLine(serverUrl: String) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(
            modifier = Modifier
                .size(8.dp)
                .clip(CircleShape)
                .background(MaterialTheme.colorScheme.primary),
        )
        Text(
            text = "Đã kết nối tới $serverUrl",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
    }
}

/** Suggestion chip với animation scale khi nhấn. */
@Composable
private fun PressableSuggestionChip(
    suggestion: Suggestion,
    onClick: () -> Unit,
) {
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed) 0.93f else 1f,
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioMediumBouncy,
            stiffness = Spring.StiffnessMedium,
        ),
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
        interactionSource = interactionSource,
        modifier = Modifier.graphicsLayer {
            scaleX = scale
            scaleY = scale
        },
    )
}

@Preview(showBackground = true)
@Composable
private fun ChatEmptyStatePreview() {
    MaterialTheme {
        ChatEmptyState(
            serverUrl = "http://192.168.1.10:18080",
            onSuggestionClick = {},
        )
    }
}
