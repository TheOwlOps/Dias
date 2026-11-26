package com.theowlops.boom.feature.bots

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import com.theowlops.boom.api.ApiResult
import com.theowlops.boom.api.BoomApiService
import com.theowlops.boom.api.BotInfo
import com.theowlops.boom.api.safeCall
import com.theowlops.boom.core.ui.components.BotAvatar
import com.theowlops.boom.core.ui.components.ShimmerBox
import com.theowlops.boom.core.ui.theme.BoomTheme
import com.theowlops.boom.core.ui.theme.BoomWarning
import kotlinx.coroutines.launch
import retrofit2.HttpException

/**
 * Roster screen: the bot list from `GET /api/bots`, backed by the real
 * endpoint (verified against `list_bots` in
 * `braining/boom-core/src/server/routes/bots.rs` — `{bots, count}` with
 * `description` / `avatar_emoji` / `is_active` / `is_primary`).
 *
 * Tapping a bot selects it for the Chat tab ([onBotSelected]); the chat
 * then sends `bot_id` with every turn. No bot is ever invented here:
 * an empty roster, a load failure, and the loading state each render
 * honestly instead of showing placeholder bots.
 *
 * Auth note: `/api/bots` requires the per-install token and this app
 * holds none yet (per-device pairing lands with phone-protocol W4), so
 * against the current core the list fails with 401 — surfaced as an
 * error state with a retry, not a fake empty roster.
 */
@Composable
fun BotListScreen(
    api: BoomApiService,
    onBotSelected: (BotInfo) -> Unit,
    selectedBotId: String? = null,
    modifier: Modifier = Modifier,
) {
    var bots by remember { mutableStateOf<List<BotInfo>>(emptyList()) }
    var loading by remember { mutableStateOf(true) }
    var error by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()

    fun loadBots() {
        loading = true
        error = null
        scope.launch {
            when (val result = safeCall { api.bots() }) {
                is ApiResult.Success -> bots = result.value.bots
                is ApiResult.Failure -> error = botsErrorText(result)
            }
            loading = false
        }
    }
    LaunchedEffect(Unit) { loadBots() }

    BotListContent(
        bots = bots,
        selectedBotId = selectedBotId,
        loading = loading,
        error = error,
        onBotSelected = onBotSelected,
        onRetry = { loadBots() },
        modifier = modifier,
    )
}

/** Pure roster UI: list / loading / error / empty. Previewable without an API. */
@Composable
fun BotListContent(
    bots: List<BotInfo>,
    selectedBotId: String?,
    loading: Boolean,
    error: String?,
    onBotSelected: (BotInfo) -> Unit,
    onRetry: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp),
    ) {
        Text(
            text = "Bot",
            style = MaterialTheme.typography.headlineMedium,
            fontWeight = FontWeight.Bold,
            modifier = Modifier.padding(top = 16.dp),
        )
        Text(
            text = "Chọn một bot để trò chuyện. Bot được chọn sẽ trả lời trong tab Chat.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(top = 4.dp),
        )
        HorizontalDivider(
            color = MaterialTheme.colorScheme.outlineVariant,
            thickness = 1.dp,
            modifier = Modifier.padding(top = 16.dp),
        )
        Spacer(Modifier.height(16.dp))

        when {
            loading -> LoadingRows()
            error != null -> RosterErrorState(message = error, onRetry = onRetry)
            bots.isEmpty() -> RosterEmptyState(onRetry = onRetry)
            else -> LazyColumn(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                items(bots, key = { it.id }) { bot ->
                    BotRow(
                        bot = bot,
                        selected = bot.id == selectedBotId,
                        onClick = { onBotSelected(bot) },
                    )
                }
            }
        }
    }
}

/** One roster row: 64dp touch target, avatar, name, description, badges.
 *  The selected row carries a --surface-2 fill + 9% border (the desktop
 *  fill-active wash); unselected rows stay flat on the black canvas. */
@Composable
private fun BotRow(
    bot: BotInfo,
    selected: Boolean,
    onClick: () -> Unit,
) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 64.dp),
        shape = RoundedCornerShape(16.dp),
        color = if (selected) MaterialTheme.colorScheme.surfaceVariant else Color.Transparent,
        border = if (selected) BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant) else null,
        onClick = onClick,
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            BotAvatar(
                botId = bot.id,
                size = 40.dp,
                variantName = bot.avatarVariant,
                colorHex = bot.avatarColor,
            )
            Spacer(Modifier.width(12.dp))
            Column(modifier = Modifier.weight(1f)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        text = bot.name.ifBlank { bot.id },
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                    if (bot.isPrimary) {
                        Spacer(Modifier.width(6.dp))
                        PrimaryBadge()
                    }
                }
                bot.description?.takeIf { it.isNotBlank() }?.let { description ->
                    Text(
                        text = description,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                if (!bot.isActive) {
                    Text(
                        text = "Tạm dừng",
                        style = MaterialTheme.typography.labelSmall,
                        color = BoomWarning,
                    )
                }
            }
            if (selected) {
                Spacer(Modifier.width(8.dp))
                Icon(
                    imageVector = Icons.Filled.Check,
                    contentDescription = "Đang chọn",
                    tint = MaterialTheme.colorScheme.primary,
                )
            }
        }
    }
}

/** Small "Chính" chip marking the Primary Bot: a white accent pill with
 *  dark text, per the desktop --accent / --accent-fg tokens. */
@Composable
private fun PrimaryBadge() {
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = MaterialTheme.colorScheme.primary,
    ) {
        Text(
            text = "Chính",
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onPrimary,
            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
        )
    }
}

/** Three shimmer rows while the roster loads. */
@Composable
private fun LoadingRows() {
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        repeat(3) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                ShimmerBox(modifier = Modifier.size(40.dp))
                Spacer(Modifier.width(12.dp))
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    ShimmerBox(modifier = Modifier.size(width = 120.dp, height = 16.dp))
                    ShimmerBox(modifier = Modifier.size(width = 200.dp, height = 12.dp))
                }
            }
        }
    }
}

/** Load failed: the honest error plus a retry. */
@Composable
private fun RosterErrorState(
    message: String,
    onRetry: () -> Unit,
) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(
            text = message,
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.error,
        )
        Button(
            onClick = onRetry,
            modifier = Modifier.heightIn(min = 48.dp),
        ) {
            Icon(
                imageVector = Icons.Filled.Refresh,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
            )
            Spacer(Modifier.width(8.dp))
            Text("Thử lại")
        }
    }
}

/** The server answered with zero bots — say so, don't invent any. */
@Composable
private fun RosterEmptyState(onRetry: () -> Unit) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(
            text = "Chưa có bot nào",
            style = MaterialTheme.typography.titleMedium,
        )
        Text(
            text = "Tạo bot mới trên máy tính rồi quay lại đây.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Button(
            onClick = onRetry,
            modifier = Modifier.heightIn(min = 48.dp),
        ) {
            Text("Làm mới")
        }
    }
}

/** User-facing text for a failed roster load. */
private fun botsErrorText(result: ApiResult.Failure): String {
    val code = (result.error as? HttpException)?.code()
    return when (code) {
        401 -> "Máy chủ yêu cầu xác thực (401) — chưa xem được danh sách bot."
        else -> "Không tải được danh sách bot: ${result.message}"
    }
}

private val SAMPLE_BOTS = listOf(
    BotInfo(
        id = "boomi",
        name = "Boomi",
        description = "Bot chính — trợ lý đa năng",
        isActive = true,
        isPrimary = true,
    ),
    BotInfo(
        id = "coder",
        name = "Coder",
        description = "Viết và sửa code, rà soát lỗi",
        isActive = true,
    ),
    BotInfo(
        id = "devops",
        name = "DevOps",
        description = "Triển khai và vận hành hệ thống",
        isActive = false,
    ),
)

@Preview(showBackground = true)
@Composable
private fun BotListContentPreview() {
    BoomTheme(darkTheme = true) {
        BotListContent(
            bots = SAMPLE_BOTS,
            selectedBotId = "boomi",
            loading = false,
            error = null,
            onBotSelected = {},
            onRetry = {},
        )
    }
}

@Preview(showBackground = true)
@Composable
private fun BotListLoadingPreview() {
    BoomTheme(darkTheme = true) {
        BotListContent(
            bots = emptyList(),
            selectedBotId = null,
            loading = true,
            error = null,
            onBotSelected = {},
            onRetry = {},
        )
    }
}

@Preview(showBackground = true)
@Composable
private fun BotListErrorPreview() {
    BoomTheme(darkTheme = true) {
        BotListContent(
            bots = emptyList(),
            selectedBotId = null,
            loading = false,
            error = "Máy chủ yêu cầu xác thực (401) — chưa xem được danh sách bot.",
            onBotSelected = {},
            onRetry = {},
        )
    }
}

@Preview(showBackground = true)
@Composable
private fun BotListEmptyPreview() {
    BoomTheme(darkTheme = true) {
        BotListContent(
            bots = emptyList(),
            selectedBotId = null,
            loading = false,
            error = null,
            onBotSelected = {},
            onRetry = {},
        )
    }
}
