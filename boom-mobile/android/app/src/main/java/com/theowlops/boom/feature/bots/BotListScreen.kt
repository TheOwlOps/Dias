package com.theowlops.boom.feature.bots

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.slideInVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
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
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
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
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import com.theowlops.boom.api.ApiResult
import com.theowlops.boom.api.BoomApiService
import com.theowlops.boom.api.BotInfo
import com.theowlops.boom.api.safeCall
import com.theowlops.boom.core.ui.components.BotAvatar
import com.theowlops.boom.core.ui.components.ShimmerBox
import com.theowlops.boom.core.ui.motion.BoomEasing
import com.theowlops.boom.core.ui.motion.BoomMotion
import com.theowlops.boom.core.ui.theme.BoomTheme
import com.theowlops.boom.core.ui.theme.BoomWarning
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import retrofit2.HttpException

/**
 * Roster screen (home): the bot list from `GET /api/bots`, backed by the
 * real endpoint (verified against `list_bots` in
 * `braining/boom-core/src/server/routes/bots.rs` — `{bots, count}` with
 * `description` / `avatar_emoji` / `is_active` / `is_primary` / `status`).
 *
 * Redesign (STUDY mobile-ux-redesign §4.2, R6): full-bleed rows (no card
 * chrome) separated by avatar-inset hairlines, 48dp avatars, and under
 * each name a LIVE status line from the API's `status` field (Q3) —
 * "Đang làm việc" while the server holds a turn for that bot, else its
 * description or "Đang rảnh". Rows enter with a 40ms stagger (M9). The
 * roster quietly re-polls every 12s so the status line stays truthful
 * while the owner watches.
 *
 * Tapping a bot selects it for the pushed chat ([onBotSelected]). No bot
 * is ever invented here: an empty roster, a load failure, and the
 * loading state each render honestly instead of placeholder bots.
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

    /** Silent refresh for the status poll: no skeleton, no error swap. */
    fun refreshBotsQuietly() {
        scope.launch {
            val result = safeCall { api.bots() }
            if (result is ApiResult.Success) bots = result.value.bots
        }
    }

    LaunchedEffect(Unit) { loadBots() }
    LaunchedEffect(Unit) {
        while (true) {
            delay(12_000)
            refreshBotsQuietly()
        }
    }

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
        // Section row (STUDY §4.2): small uppercase label + a 48dp ghost
        // refresh icon button — no toolbar bar, no headline block.
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 16.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "BOT CỦA ANH",
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.weight(1f),
            )
            IconButton(onClick = onRetry, modifier = Modifier.size(48.dp)) {
                Icon(
                    imageVector = Icons.Filled.Refresh,
                    contentDescription = "Làm mới danh sách bot",
                    modifier = Modifier.size(18.dp),
                )
            }
        }

        when {
            loading -> LoadingRows()
            error != null -> RosterErrorState(message = error, onRetry = onRetry)
            bots.isEmpty() -> RosterEmptyState(onRetry = onRetry)
            else -> LazyColumn(modifier = Modifier.fillMaxWidth()) {
                itemsIndexed(bots, key = { _, bot -> bot.id }) { index, bot ->
                    BotRow(
                        bot = bot,
                        selected = bot.id == selectedBotId,
                        index = index,
                        showDivider = index < bots.lastIndex,
                        onClick = { onBotSelected(bot) },
                    )
                }
            }
        }
    }
}

/**
 * One roster row: 72dp full-bleed, 48dp avatar, name 16/600, live
 * status line under the name. Entrance: rise 12dp + fade over 240ms,
 * staggered 40ms for the first six rows (M9). The hairline under a row
 * is inset to the text column (avatar 48 + gap 12).
 */
@Composable
private fun BotRow(
    bot: BotInfo,
    selected: Boolean,
    index: Int,
    showDivider: Boolean,
    onClick: () -> Unit,
) {
    var visible by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { visible = true }
    AnimatedVisibility(
        visible = visible,
        enter = fadeIn(
            animationSpec = tween(
                durationMillis = 240,
                delayMillis = if (index < 6) index * BoomMotion.StaggerStepSm else 0,
                easing = BoomEasing.Standard,
            ),
        ) + slideInVertically(
            animationSpec = tween(
                durationMillis = 240,
                delayMillis = if (index < 6) index * BoomMotion.StaggerStepSm else 0,
                easing = BoomEasing.Standard,
            ),
            initialOffsetY = { 24 },
        ),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .background(
                    if (selected) MaterialTheme.colorScheme.surface
                    else MaterialTheme.colorScheme.background
                ),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 72.dp)
                    .clickable(onClick = onClick)
                    .padding(horizontal = 4.dp, vertical = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                BotAvatar(
                    botId = bot.id,
                    size = 48.dp,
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
                    BotStatusLine(bot = bot)
                }
            }
            if (showDivider) {
                HorizontalDivider(
                    color = MaterialTheme.colorScheme.outlineVariant,
                    thickness = 1.dp,
                    modifier = Modifier.padding(start = 64.dp),
                )
            }
        }
    }
}

/**
 * The line under a roster bot's name (Q3): the bot's REAL state from
 * the API `status` field. Working wins over everything; a paused bot
 * says so; an idle bot shows its description, falling back to
 * "Đang rảnh". Older servers without the field degrade to description.
 */
@Composable
private fun BotStatusLine(bot: BotInfo) {
    val working = bot.status?.isWorking == true
    val text = when {
        working -> "Đang làm việc"
        !bot.isActive -> "Tạm dừng"
        !bot.description.isNullOrBlank() -> bot.description!!
        bot.status != null -> "Đang rảnh"
        else -> ""
    }
    if (text.isEmpty() && !working) return
    Row(
        verticalAlignment = Alignment.CenterVertically,
        modifier = Modifier.padding(top = 2.dp),
    ) {
        if (working) {
            Box(
                modifier = Modifier
                    .size(7.dp)
                    .clip(CircleShape)
                    .background(BoomWarning),
            )
            Spacer(Modifier.width(6.dp))
        }
        Text(
            text = text,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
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

/** Three shimmer rows while the roster loads (M8: real shimmer sweep). */
@Composable
private fun LoadingRows() {
    Column {
        repeat(3) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 72.dp)
                    .padding(horizontal = 4.dp, vertical = 12.dp),
            ) {
                ShimmerBox(modifier = Modifier.size(48.dp))
                Spacer(Modifier.width(12.dp))
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    ShimmerBox(modifier = Modifier.size(width = 120.dp, height = 14.dp))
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
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 48.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        BotAvatar(botId = "boomi", size = 56.dp)
        Text(
            text = "Chưa có bot nào",
            style = MaterialTheme.typography.titleMedium,
        )
        Text(
            text = "Tạo bot đầu tiên trong app Boom trên máy tính.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.height(4.dp))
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
