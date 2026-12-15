package com.theowlops.dias.feature.settings

import androidx.compose.animation.core.Animatable
import androidx.compose.ui.draw.clip
import androidx.compose.ui.Alignment
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.background
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialogDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.theowlops.dias.api.ApiResult
import com.theowlops.dias.api.DiasApiService
import com.theowlops.dias.api.HealthResponse
import com.theowlops.dias.api.safeCall
import com.theowlops.dias.core.ui.motion.DiasEasing
import com.theowlops.dias.core.ui.motion.DiasMotion
import com.theowlops.dias.core.ui.motion.dialogEnterSpec
import com.theowlops.dias.core.ui.motion.dialogExitSpec
import com.theowlops.dias.core.ui.motion.isReducedMotion
import com.theowlops.dias.core.ui.motion.motionSpec
import com.theowlops.dias.core.ui.theme.DiasSuccess
import com.theowlops.dias.core.ui.theme.DiasTheme
import com.theowlops.dias.core.ui.theme.DiasWorking
import com.theowlops.dias.data.ConnectionStatus
import com.theowlops.dias.data.DEFAULT_SERVER_URL
import com.theowlops.dias.data.SettingsRepository
import kotlinx.coroutines.launch

private const val APP_VERSION = "0.1.0"

/**
 * Post-setup settings: view/edit the server URL, live connection status,
 * about info, and a reset action that clears the setup flag — [DiasApp]
 * observes the flag and shows the setup wizard again automatically.
 * Provider/model configuration is a desktop concern and is not shown here.
 *
 * The server section shows the live connection status from `GET /api/health`
 * (probed on open and whenever the URL changes) and a "Kiểm tra kết nối"
 * button that really calls the API. [onReshowWizard] is an optional hook
 * for callers that host the wizard themselves; it defaults to a no-op.
 */
@Composable
fun SettingsScreen(
    repository: SettingsRepository,
    api: DiasApiService,
    onReshowWizard: () -> Unit = {},
) {
    val scope = rememberCoroutineScope()
    val serverUrl by repository.serverUrl.collectAsStateWithLifecycle(
        initialValue = DEFAULT_SERVER_URL,
    )
    val apiToken by repository.apiToken.collectAsStateWithLifecycle(initialValue = null)

    var showServerDialog by remember { mutableStateOf(false) }
    var showTokenDialog by remember { mutableStateOf(false) }
    var showLogoutDialog by remember { mutableStateOf(false) }
    var showResetDialog by remember { mutableStateOf(false) }

    var connectionStatus by remember { mutableStateOf(ConnectionStatus.UNKNOWN) }
    var health by remember { mutableStateOf<HealthResponse?>(null) }
    var checking by remember { mutableStateOf(false) }

    fun checkConnection() {
        checking = true
        connectionStatus = ConnectionStatus.CHECKING
        scope.launch {
            when (val result = safeCall { api.health() }) {
                is ApiResult.Success -> {
                    health = result.value
                    connectionStatus = ConnectionStatus.CONNECTED
                }
                is ApiResult.Failure -> {
                    health = null
                    connectionStatus = ConnectionStatus.DISCONNECTED
                }
            }
            checking = false
        }
    }
    // Probe on open and whenever the server URL changes (e.g. right after
    // saving a new address in the dialog below).
    LaunchedEffect(serverUrl) { checkConnection() }

    SettingsContent(
        serverUrl = serverUrl,
        hasToken = !apiToken.isNullOrBlank(),
        connectionStatus = connectionStatus,
        health = health,
        checking = checking,
        onCheckConnection = { checkConnection() },
        onEditServer = { showServerDialog = true },
        onEditToken = { showTokenDialog = true },
        onLogout = { showLogoutDialog = true },
        onReset = { showResetDialog = true },
    )

    if (showServerDialog) {
        ServerUrlDialog(
            currentUrl = serverUrl,
            onDismiss = { showServerDialog = false },
            onSave = { newUrl ->
                scope.launch {
                    repository.setServerUrl(newUrl)
                    showServerDialog = false
                }
            },
        )
    }

    if (showTokenDialog) {
        TokenDialog(
            onDismiss = { showTokenDialog = false },
            onSave = { newToken ->
                scope.launch {
                    repository.setApiToken(newToken)
                    showTokenDialog = false
                }
            },
        )
    }

    if (showLogoutDialog) {
        LogoutConfirmDialog(
            onDismiss = { showLogoutDialog = false },
            onConfirm = {
                scope.launch {
                    // Clearing the token + setup flag signs the app out:
                    // DiasApp observes the flag and returns to the wizard.
                    repository.setApiToken(null)
                    repository.setSetupComplete(false)
                    onReshowWizard()
                }
                showLogoutDialog = false
            },
        )
    }

    if (showResetDialog) {
        ResetConfirmDialog(
            onDismiss = { showResetDialog = false },
            onConfirm = {
                scope.launch {
                    repository.setApiToken(null)
                    repository.setSetupComplete(false)
                    onReshowWizard()
                }
                showResetDialog = false
            },
        )
    }
}

/**
 * A settings [SectionCard] that fades in and slides up 16dp when the screen
 * opens, staggered by [index] * [DiasMotion.StaggerStep] over the shared
 * 250ms entrance token. Under reduced motion only the fade remains.
 */
@Composable
private fun AnimatedSectionCard(
    index: Int,
    title: String,
    content: @Composable () -> Unit,
) {
    var visible by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { visible = true }
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = motionSpec(
            tween(
                durationMillis = DiasMotion.Enter,
                delayMillis = index * DiasMotion.StaggerStep,
                easing = DiasEasing.Standard,
            ),
        ),
        label = "sectionCardProgress",
    )
    val reduced = isReducedMotion()
    SectionCard(
        title = title,
        modifier = Modifier.graphicsLayer {
            alpha = progress
            translationY = if (reduced) 0f else (1f - progress) * 16.dp.toPx()
        },
        content = content,
    )
}

/** Labeled card used for each settings section. */
@Composable
private fun SectionCard(
    title: String,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    Card(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
        ),
    ) {
        Column(modifier = Modifier.padding(16.dp)) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            Spacer(Modifier.height(8.dp))
            content()
        }
    }
}

/** Dialog to edit the backend server URL. */
@Composable
private fun ServerUrlDialog(
    currentUrl: String,
    onDismiss: () -> Unit,
    onSave: (String) -> Unit,
) {
    var url by remember(currentUrl) { mutableStateOf(currentUrl) }

    ScaleFadeDialog(onDismissRequest = onDismiss) { dismiss ->
        DialogPanel(
            title = "Server URL",
            body = {
                OutlinedTextField(
                    value = url,
                    onValueChange = { url = it },
                    label = { Text("Server URL") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            buttons = {
                TextButton(onClick = { dismiss(onDismiss) }) {
                    Text("Cancel")
                }
                TextButton(
                    onClick = { dismiss { onSave(url) } },
                    enabled = url.isNotBlank(),
                ) {
                    Text("Save")
                }
            },
        )
    }
}

/**
 * Dialog to replace the saved API token. The current token is never shown —
 * the field starts empty and only the new value is written.
 */
@Composable
private fun TokenDialog(
    onDismiss: () -> Unit,
    onSave: (String) -> Unit,
) {
    var token by remember { mutableStateOf("") }

    ScaleFadeDialog(onDismissRequest = onDismiss) { dismiss ->
        DialogPanel(
            title = "Đổi token",
            body = {
                OutlinedTextField(
                    value = token,
                    onValueChange = { token = it },
                    label = { Text("Token") },
                    placeholder = { Text("Trong file .api_token của máy chủ") },
                    singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            buttons = {
                TextButton(onClick = { dismiss(onDismiss) }) {
                    Text("Huỷ")
                }
                TextButton(
                    onClick = { dismiss { onSave(token.trim()) } },
                    enabled = token.isNotBlank(),
                ) {
                    Text("Lưu")
                }
            },
        )
    }
}

/** Confirmation dialog shown before signing out (clears token + setup). */
@Composable
private fun LogoutConfirmDialog(
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) {
    ScaleFadeDialog(onDismissRequest = onDismiss) { dismiss ->
        DialogPanel(
            title = "Đăng xuất?",
            body = {
                Text(
                    "Token đã lưu sẽ bị xoá và app quay lại trình hướng dẫn thiết lập.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            },
            buttons = {
                TextButton(onClick = { dismiss(onDismiss) }) {
                    Text("Huỷ")
                }
                TextButton(onClick = { dismiss(onConfirm) }) {
                    Text("Đăng xuất", color = MaterialTheme.colorScheme.error)
                }
            },
        )
    }
}

/** Confirmation dialog shown before the destructive "Reset setup" action. */
@Composable
private fun ResetConfirmDialog(
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) {
    ScaleFadeDialog(onDismissRequest = onDismiss) { dismiss ->
        DialogPanel(
            title = "Reset setup?",
            body = {
                Text(
                    "This clears the saved setup and shows the setup wizard again.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            },
            buttons = {
                TextButton(onClick = { dismiss(onDismiss) }) {
                    Text("Cancel")
                }
                TextButton(onClick = { dismiss(onConfirm) }) {
                    Text("Reset", color = MaterialTheme.colorScheme.error)
                }
            },
        )
    }
}

/** M3 AlertDialog-styled panel (shape/colors/elevation match AlertDialogDefaults). */
@Composable
private fun DialogPanel(
    title: String,
    body: @Composable () -> Unit,
    buttons: @Composable RowScope.() -> Unit,
) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = AlertDialogDefaults.shape,
        color = AlertDialogDefaults.containerColor,
        tonalElevation = AlertDialogDefaults.TonalElevation,
    ) {
        Column(modifier = Modifier.padding(24.dp)) {
            Text(
                title,
                style = MaterialTheme.typography.headlineSmall,
                color = AlertDialogDefaults.titleContentColor,
            )
            Spacer(Modifier.height(16.dp))
            body()
            Spacer(Modifier.height(24.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.End,
            ) {
                buttons()
            }
        }
    }
}

/**
 * Dialog with scale (0.95 → 1.0) + fade enter/exit animation: entrance is
 * the shared panel spring (dialog enter spec), exit is the 200ms
 * accelerating dialog-exit spec; under reduced motion both snap.
 *
 * [content] receives an animated-dismiss function: call `dismiss { ... }` to
 * play the exit animation first and only then run the final action (hiding the
 * dialog, saving, ...). Back press and outside taps are routed through the
 * same animated dismiss.
 */
@Composable
private fun ScaleFadeDialog(
    onDismissRequest: () -> Unit,
    content: @Composable (dismiss: (() -> Unit) -> Unit) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val progress = remember { Animatable(0f) }
    var exitStarted by remember { mutableStateOf(false) }
    val reduced = isReducedMotion()

    // Enter animation on first composition.
    LaunchedEffect(Unit) {
        if (reduced) {
            progress.snapTo(1f)
        } else {
            progress.animateTo(1f, animationSpec = dialogEnterSpec())
        }
    }

    val dismiss: (() -> Unit) -> Unit = { action ->
        if (!exitStarted) {
            exitStarted = true
            scope.launch {
                if (reduced) {
                    progress.snapTo(0f)
                } else {
                    progress.animateTo(0f, animationSpec = dialogExitSpec())
                }
                action()
            }
        }
    }

    Dialog(onDismissRequest = { dismiss(onDismissRequest) }) {
        Box(
            modifier = Modifier.graphicsLayer {
                val s = 0.95f + 0.05f * progress.value
                scaleX = s
                scaleY = s
                alpha = progress.value
            },
        ) {
            content(dismiss)
        }
    }
}

/** Pure settings layout: sections, live status, and actions. Previewable without a repository. */
@Composable
fun SettingsContent(
    serverUrl: String,
    hasToken: Boolean,
    connectionStatus: ConnectionStatus,
    health: HealthResponse?,
    checking: Boolean,
    onCheckConnection: () -> Unit,
    onEditServer: () -> Unit,
    onEditToken: () -> Unit,
    onLogout: () -> Unit,
    onReset: () -> Unit,
) {
    // Title fades in when the screen opens.
    var titleVisible by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { titleVisible = true }
    val titleAlpha by animateFloatAsState(
        targetValue = if (titleVisible) 1f else 0f,
        animationSpec = motionSpec(
            tween(durationMillis = DiasMotion.Enter, easing = DiasEasing.Standard),
        ),
        label = "settingsTitleAlpha",
    )

    // Edit button: M3 ripple stays enabled (default indication, never disabled);
    // a subtle 0.96x press scale is layered on top via graphicsLayer.
    val editInteractions = remember { MutableInteractionSource() }
    val editPressed by editInteractions.collectIsPressedAsState()
    val editScale by animateFloatAsState(
        targetValue = if (editPressed) 0.96f else 1f,
        animationSpec = motionSpec(DiasEasing.springPanel()),
        label = "editPressScale",
    )

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(24.dp),
    ) {
        Text(
            "Cài đặt",
            style = MaterialTheme.typography.headlineMedium,
            fontWeight = FontWeight.Bold,
            modifier = Modifier.graphicsLayer { alpha = titleAlpha },
        )
        Spacer(Modifier.height(16.dp))

        // --- Máy chủ --------------------------------------------------------
        AnimatedSectionCard(index = 0, title = "Máy chủ") {
            Text(
                "Địa chỉ máy chủ Dias mà app đang kết nối.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(8.dp))
            Text(
                serverUrl,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(12.dp))
            ConnectionStatusRow(
                status = connectionStatus,
                health = health,
                checking = checking,
                onCheckConnection = onCheckConnection,
            )
            Spacer(Modifier.height(12.dp))
            Button(
                onClick = onEditServer,
                interactionSource = editInteractions,
                modifier = Modifier.heightIn(min = 48.dp),
            ) {
                Text(
                    "Đổi địa chỉ",
                    modifier = Modifier.graphicsLayer {
                        scaleX = editScale
                        scaleY = editScale
                    },
                )
            }
        }
        Spacer(Modifier.height(12.dp))

        // --- Đăng nhập -------------------------------------------------------
        // Token status only: the token value itself is never displayed.
        AnimatedSectionCard(index = 1, title = "Đăng nhập") {
            Text(
                if (hasToken) "Đã lưu token ••••" else "Chưa có token",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(12.dp))
            Row(verticalAlignment = Alignment.CenterVertically) {
                Button(
                    onClick = onEditToken,
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text("Đổi token")
                }
                Spacer(Modifier.width(8.dp))
                TextButton(
                    onClick = onLogout,
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text("Đăng xuất", color = MaterialTheme.colorScheme.error)
                }
            }
        }
        Spacer(Modifier.height(12.dp))

        // --- Giới thiệu ------------------------------------------------------
        AnimatedSectionCard(index = 2, title = "Giới thiệu") {
            Text("Dias — AI agent harness", style = MaterialTheme.typography.bodyMedium)
            Text(
                "Phiên bản $APP_VERSION",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Spacer(Modifier.height(24.dp))

        // --- Vùng nguy hiểm --------------------------------------------------
        Text(
            "Vùng nguy hiểm",
            style = MaterialTheme.typography.titleSmall,
            color = MaterialTheme.colorScheme.error,
        )
        Text(
            "Xoá thiết lập đã lưu và mở lại trình hướng dẫn.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.height(8.dp))
        TextButton(
            onClick = onReset,
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 48.dp),
        ) {
            Text("Đặt lại thiết lập", color = MaterialTheme.colorScheme.error)
        }
    }
}

/** Live server status (from the `GET /api/health` probe) + a real re-check button. */
@Composable
private fun ConnectionStatusRow(
    status: ConnectionStatus,
    health: HealthResponse?,
    checking: Boolean,
    onCheckConnection: () -> Unit,
) {
    val (dotColor, label) = when (status) {
        ConnectionStatus.CONNECTED -> DiasSuccess to "Đã kết nối"
        ConnectionStatus.DISCONNECTED -> MaterialTheme.colorScheme.error to "Mất kết nối"
        ConnectionStatus.CHECKING -> DiasWorking to "Đang kiểm tra…"
        ConnectionStatus.UNKNOWN -> MaterialTheme.colorScheme.onSurfaceVariant to "Chưa kiểm tra"
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Box(
            modifier = Modifier
                .size(8.dp)
                .clip(CircleShape)
                .background(dotColor),
        )
        Spacer(Modifier.width(8.dp))
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = label,
                style = MaterialTheme.typography.bodyMedium,
            )
            if (status == ConnectionStatus.CONNECTED && health != null) {
                // Status line only: connection + model + version. Uptime and
                // tool/skill counts are dev-facing numbers, not shown here.
                Text(
                    text = "Model: ${health.model ?: "—"} · Phiên bản ${health.version ?: "—"}",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            if (status == ConnectionStatus.DISCONNECTED) {
                Text(
                    text = "Kiểm tra địa chỉ máy chủ và mạng LAN rồi thử lại.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
    Spacer(Modifier.height(12.dp))
    Button(
        onClick = onCheckConnection,
        enabled = !checking,
        modifier = Modifier.heightIn(min = 48.dp),
    ) {
        Text(if (checking) "Đang kiểm tra…" else "Kiểm tra kết nối")
    }
}

@Preview(showBackground = true)
@Composable
private fun SettingsContentConnectedPreview() {
    DiasTheme(darkTheme = true) {
        SettingsContent(
            serverUrl = "http://192.168.1.10:18080",
            connectionStatus = ConnectionStatus.CONNECTED,
            health = HealthResponse(
                status = "ok",
                model = "claude-sonnet-4-6",
                version = "0.4.3",
            ),
            hasToken = true,
            checking = false,
            onCheckConnection = {},
            onEditServer = {},
            onEditToken = {},
            onLogout = {},
            onReset = {},
        )
    }
}

@Preview(showBackground = true)
@Composable
private fun SettingsContentDisconnectedPreview() {
    DiasTheme(darkTheme = true) {
        SettingsContent(
            serverUrl = "http://192.168.1.10:18080",
            connectionStatus = ConnectionStatus.DISCONNECTED,
            health = null,
            hasToken = true,
            checking = false,
            onCheckConnection = {},
            onEditServer = {},
            onEditToken = {},
            onLogout = {},
            onReset = {},
        )
    }
}

@Preview(showBackground = true)
@Composable
private fun SettingsContentCheckingPreview() {
    DiasTheme(darkTheme = true) {
        SettingsContent(
            serverUrl = "http://192.168.1.10:18080",
            connectionStatus = ConnectionStatus.CHECKING,
            health = null,
            hasToken = false,
            checking = true,
            onCheckConnection = {},
            onEditServer = {},
            onEditToken = {},
            onLogout = {},
            onReset = {},
        )
    }
}
