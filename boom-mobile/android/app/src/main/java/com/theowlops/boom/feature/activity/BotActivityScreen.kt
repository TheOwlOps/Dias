package com.theowlops.boom.feature.activity

import android.graphics.BitmapFactory
import android.util.Base64
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshots.SnapshotStateList
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.dp
import com.theowlops.boom.api.ApiResult
import com.theowlops.boom.api.BoomApiService
import com.theowlops.boom.api.BoomSseClient
import com.theowlops.boom.api.BotInfo
import com.theowlops.boom.api.safeCall
import com.theowlops.boom.core.ui.theme.BoomWarning
import kotlinx.coroutines.delay
import okhttp3.Call
import org.json.JSONObject

/**
 * Bot Activity screen (R9): watch what the bot is doing on its own
 * machine — a live view of the bot's browser plus the running turn's
 * step feed. VIEW-ONLY by design: frames come from the same
 * `GET /api/browser/view?bot_id=` SSE stream the desktop uses, and this
 * screen never calls the view input/control endpoints.
 *
 * Honesty rules: the frame area shows a real frame or an explicit
 * state (browser not running / bot idle) — never a placeholder image;
 * the status line comes from the API `status` field polled every 4s;
 * the step feed shows the current chat turn's real phases, recorded by
 * [com.theowlops.boom.feature.chat.ChatScreen] into [steps].
 */
@Composable
fun BotActivityScreen(
    api: BoomApiService,
    sseClient: BoomSseClient?,
    bot: BotInfo,
    steps: SnapshotStateList<String>,
    onBack: () -> Unit,
) {
    var bitmap by remember { mutableStateOf<ImageBitmap?>(null) }
    var frameState by remember { mutableStateOf("Đang nối tới trình duyệt của bot…") }
    var working by remember { mutableStateOf(bot.status?.isWorking == true) }
    var dims by remember { mutableStateOf("") }
    var frameCount by remember { mutableStateOf(0) }

    // Live frame stream: connect on entry, cancel on exit (the server
    // refcount drops and issues view_stop for the bot).
    DisposableEffect(bot.id, sseClient) {
        var call: Call? = null
        if (sseClient != null) {
            call = sseClient.streamBrowserView(
                bot.id,
                object : BoomSseClient.Listener {
                    override fun onEvent(name: String, data: JSONObject) {
                        when (name) {
                            "frame" -> {
                                val b64 = data.optString("jpeg_base64")
                                if (b64.isNotEmpty()) {
                                    try {
                                        val bytes = Base64.decode(b64, Base64.DEFAULT)
                                        val bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
                                        if (bmp != null) {
                                            bitmap = bmp.asImageBitmap()
                                            frameCount++
                                            val w = data.optInt("width")
                                            val h = data.optInt("height")
                                            if (w > 0 && h > 0) dims = "$w×$h"
                                        }
                                    } catch (_: Exception) {
                                        // A corrupt frame is dropped; the
                                        // next one replaces it.
                                    }
                                }
                            }
                            "error" -> frameState = "Trình duyệt của bot chưa chạy"
                        }
                    }

                    override fun onFailure(error: Throwable, httpCode: Int?) {
                        frameState = "Không mở được hình trình duyệt" +
                            (httpCode?.let { " (HTTP $it)" } ?: "")
                    }

                    override fun onClosed() = Unit
                },
            )
        } else {
            frameState = "Chưa nối được tới gateway"
        }
        onDispose { call?.cancel() }
    }

    // Status poll: the roster status field is the source of truth for
    // "is this bot working right now".
    LaunchedEffect(bot.id) {
        while (true) {
            val result = safeCall { api.bots() }
            if (result is ApiResult.Success) {
                result.value.bots.firstOrNull { it.id == bot.id }?.let {
                    working = it.status?.isWorking == true
                }
            }
            delay(4000)
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp),
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            modifier = Modifier.padding(vertical = 4.dp),
        ) {
            IconButton(onClick = onBack) {
                Icon(
                    imageVector = Icons.Filled.ArrowBack,
                    contentDescription = "Quay lại chat",
                )
            }
            Text(
                text = "Hoạt động · ${bot.name}",
                style = MaterialTheme.typography.titleLarge,
                maxLines = 1,
            )
        }

        // Frame area: 16:10 stage; a real frame, or an honest state.
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .aspectRatio(16f / 10f)
                .clip(RoundedCornerShape(14.dp))
                .background(MaterialTheme.colorScheme.surface)
                .border(
                    1.dp,
                    MaterialTheme.colorScheme.outlineVariant,
                    RoundedCornerShape(14.dp),
                ),
            contentAlignment = Alignment.Center,
        ) {
            val bmp = bitmap
            if (bmp != null) {
                Image(
                    bitmap = bmp,
                    contentDescription = "Màn hình trình duyệt của bot",
                    modifier = Modifier.fillMaxSize(),
                    contentScale = ContentScale.Fit,
                )
            } else {
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    modifier = Modifier.padding(20.dp),
                ) {
                    Text(
                        text = if (frameCount == 0 && !working) "Bot đang rảnh" else frameState,
                        style = MaterialTheme.typography.titleSmall,
                    )
                    Spacer(Modifier.height(6.dp))
                    Text(
                        text = "Chỉ xem — không điều khiển từ điện thoại.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }

        // Live status line from the API status field.
        Row(
            verticalAlignment = Alignment.CenterVertically,
            modifier = Modifier.padding(top = 12.dp, bottom = 4.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(8.dp)
                    .clip(CircleShape)
                    .background(
                        if (working) BoomWarning
                        else MaterialTheme.colorScheme.onSurfaceVariant
                    ),
            )
            Spacer(Modifier.width(8.dp))
            Text(
                text = if (working) {
                    "${bot.name} đang làm việc"
                } else {
                    "${bot.name} đang rảnh — không thao tác lúc này"
                },
                style = MaterialTheme.typography.bodyMedium,
                modifier = Modifier.weight(1f),
            )
            if (dims.isNotEmpty()) {
                Text(
                    text = dims,
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }

        Text(
            text = "CÁC BƯỚC ĐANG CHẠY",
            style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(top = 12.dp, bottom = 4.dp),
        )
        if (steps.isEmpty()) {
            Text(
                text = "Chưa có bước nào trong lượt này.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        } else {
            LazyColumn(modifier = Modifier.fillMaxWidth()) {
                items(steps) { step ->
                    Text(
                        text = step,
                        style = MaterialTheme.typography.bodyMedium,
                        modifier = Modifier.padding(vertical = 7.dp),
                    )
                    HorizontalDivider(
                        color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f),
                        thickness = 1.dp,
                    )
                }
            }
        }
    }
}
