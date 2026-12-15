package com.theowlops.dias.feature.setup

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.ExperimentalAnimationApi
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.MutableTransitionState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.keyframes
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Error
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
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
import androidx.compose.ui.composed
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.theowlops.dias.api.ApiResult
import com.theowlops.dias.api.DiasApiService
import com.theowlops.dias.api.ProviderConfigRequest
import com.theowlops.dias.api.safeCall
import com.theowlops.dias.core.ui.components.DiasiAvatar
import com.theowlops.dias.core.ui.components.ShimmerBox
import com.theowlops.dias.core.ui.motion.DiasEasing
import com.theowlops.dias.core.ui.motion.DiasMotion
import com.theowlops.dias.core.ui.motion.isReducedMotion
import com.theowlops.dias.core.ui.motion.motionSpec
import com.theowlops.dias.core.ui.theme.DiasSuccess
import com.theowlops.dias.data.DEFAULT_SERVER_URL
import com.theowlops.dias.data.PROVIDER_CATALOG
import com.theowlops.dias.data.SettingsRepository
import com.theowlops.dias.data.UiProvider
import com.theowlops.dias.data.normalizeBaseUrl
import kotlinx.coroutines.launch
import retrofit2.HttpException
import kotlin.math.roundToInt

private const val STEP_WELCOME = 0
private const val STEP_SERVER = 1
private const val STEP_PROVIDER = 2
private const val TOTAL_STEPS = 3

/** Duration of the validation shake (x wobble, 2 oscillations). */
private const val SHAKE_MS = 300

/** Outcome of the "Test connection" check in step 1. */
private sealed interface ConnCheck {
    data object Idle : ConnCheck
    data object Checking : ConnCheck
    data class Done(
        val ok: Boolean,
        val message: String,
        val testedUrl: String,
        val testedToken: String,
    ) : ConnCheck
}

/**
 * First-run wizard: welcome -> backend server URL -> LLM provider setup.
 *
 * The API client is rebuilt from the server URL via [apiFactory], because
 * Retrofit's base URL is fixed at client creation time.
 */
@OptIn(ExperimentalAnimationApi::class)
@Composable
fun SetupWizard(
    onComplete: () -> Unit,
    apiFactory: (String, String?) -> DiasApiService,
    repo: SettingsRepository,
) {
    var step by remember { mutableStateOf(STEP_WELCOME) }
    // Direction of the last navigation, drives the slide direction of the
    // AnimatedContent transition below.
    var goingForward by remember { mutableStateOf(true) }
    val scope = rememberCoroutineScope()
    val reduced = isReducedMotion()

    // Smoothly animated progress (0..1) as the user moves between steps.
    val progressTarget = (step + 1) / TOTAL_STEPS.toFloat()
    val animatedProgress by animateFloatAsState(
        targetValue = progressTarget,
        animationSpec = motionSpec(
            tween(
                durationMillis = DiasMotion.Panel,
                easing = DiasEasing.Panel,
            ),
        ),
        label = "wizardProgress",
    )

    Column(modifier = Modifier.fillMaxSize().padding(24.dp)) {
        // Progress bar + optional Back button.
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (step > STEP_WELCOME) {
                val backInteractions = remember { MutableInteractionSource() }
                IconButton(
                    onClick = {
                        goingForward = false
                        step--
                    },
                    interactionSource = backInteractions,
                    modifier = Modifier.pressScale(backInteractions),
                ) {
                    Icon(Icons.Filled.ArrowBack, contentDescription = "Back")
                }
            }
            LinearProgressIndicator(
                // Float overload: present in every material3 version (the
                // lambda overload only exists on newer releases).
                progress = animatedProgress,
                modifier = Modifier
                    .weight(1f)
                    .padding(start = if (step > STEP_WELCOME) 8.dp else 0.dp),
            )
            Spacer(Modifier.width(48.dp)) // visual balance against the back button
        }

        Spacer(Modifier.height(16.dp))

        // Direction-aware step transition: horizontal slide + fade.
        AnimatedContent(
            targetState = step,
            modifier = Modifier.weight(1f).fillMaxWidth(),
            transitionSpec = {
                if (reduced) {
                    // Reduced motion: steps cross-fade, no sliding.
                    fadeIn(
                        tween(durationMillis = DiasMotion.EnterSm, easing = LinearEasing),
                    ) togetherWith fadeOut(
                        tween(durationMillis = DiasMotion.ExitSm, easing = LinearEasing),
                    )
                } else {
                    val slideSpec = tween<IntOffset>(
                        durationMillis = DiasMotion.Panel,
                        easing = DiasEasing.Panel,
                    )
                    val fadeSpec = tween<Float>(
                        durationMillis = DiasMotion.Panel,
                        easing = DiasEasing.Panel,
                    )
                    if (goingForward) {
                        // Next: new step slides in from the right.
                        (slideInHorizontally(slideSpec) { it } + fadeIn(fadeSpec)) togetherWith
                            (slideOutHorizontally(slideSpec) { -it } + fadeOut(fadeSpec))
                    } else {
                        // Back: new step slides in from the left.
                        (slideInHorizontally(slideSpec) { -it } + fadeIn(fadeSpec)) togetherWith
                            (slideOutHorizontally(slideSpec) { it } + fadeOut(fadeSpec))
                    }
                }
            },
            label = "wizardStep",
        ) { targetStep ->
            when (targetStep) {
                STEP_WELCOME -> WelcomeStep(onNext = {
                    goingForward = true
                    step = STEP_SERVER
                })
                STEP_SERVER -> ServerStep(
                    repo = repo,
                    apiFactory = apiFactory,
                    onNext = { verifiedUrl, verifiedToken ->
                        goingForward = true
                        scope.launch {
                            // Persist the verified URL + token before moving on.
                            repo.setServerUrl(verifiedUrl)
                            repo.setApiToken(verifiedToken.ifBlank { null })
                            step = STEP_PROVIDER
                        }
                    },
                )
                STEP_PROVIDER -> ProviderStep(
                    repo = repo,
                    apiFactory = apiFactory,
                    onComplete = {
                        scope.launch {
                            repo.setSetupComplete(true)
                            onComplete()
                        }
                    },
                )
            }
        }
    }
}

/**
 * Press-scale modifier: shrinks the element slightly while it is pressed,
 * giving tactile feedback on buttons.
 */
private fun Modifier.pressScale(
    interactionSource: MutableInteractionSource,
    enabled: Boolean = true,
): Modifier = composed {
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed && enabled) 0.94f else 1f,
        animationSpec = motionSpec(DiasEasing.springPanel()),
        label = "pressScale",
    )
    graphicsLayer {
        scaleX = scale
        scaleY = scale
    }
}

/**
 * Wizard button with press-scale feedback. Primary buttons (the main CTA of
 * a step) get extra elevation so they stand out from secondary actions.
 */
@Composable
private fun WizardButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    primary: Boolean = false,
    content: @Composable RowScope.() -> Unit,
) {
    val interactionSource = remember { MutableInteractionSource() }
    Button(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.pressScale(interactionSource, enabled),
        interactionSource = interactionSource,
        elevation = if (primary) {
            ButtonDefaults.buttonElevation(
                defaultElevation = 6.dp,
                pressedElevation = 2.dp,
                disabledElevation = 0.dp,
            )
        } else {
            ButtonDefaults.buttonElevation()
        },
        content = content,
    )
}

/**
 * One-shot entrance for step content: fades in and rises 16dp, slightly
 * delayed so it staggers behind the horizontal step transition. Under
 * reduced motion only the fade remains.
 */
@Composable
private fun StepEntrance(content: @Composable () -> Unit) {
    val density = LocalDensity.current
    val risePx = remember(density) { with(density) { 16.dp.roundToPx() } }
    AnimatedVisibility(
        visibleState = remember {
            MutableTransitionState(false).apply { targetState = true }
        },
        enter = if (isReducedMotion()) {
            fadeIn(
                animationSpec = tween(
                    durationMillis = DiasMotion.EnterSm,
                    delayMillis = 60,
                    easing = LinearEasing,
                ),
            )
        } else {
            fadeIn(
                animationSpec = tween(
                    durationMillis = DiasMotion.Enter,
                    delayMillis = 60,
                    easing = DiasEasing.Standard,
                ),
            ) + slideInVertically(
                animationSpec = tween(
                    durationMillis = DiasMotion.Enter,
                    delayMillis = 60,
                    easing = DiasEasing.Standard,
                ),
            ) { risePx }
        },
        label = "stepEntrance",
    ) {
        content()
    }
}

/**
 * OutlinedTextField with a subtle focus animation (gentle scale-up) and an
 * animated inline error message. Increment [shakeTrigger] to play a short
 * horizontal shake (2 oscillations, 300ms) for validation failures.
 */
@Composable
private fun AnimatedTextField(
    value: String,
    onValueChange: (String) -> Unit,
    label: @Composable () -> Unit,
    modifier: Modifier = Modifier,
    placeholder: @Composable (() -> Unit)? = null,
    singleLine: Boolean = true,
    keyboardOptions: KeyboardOptions = KeyboardOptions.Default,
    visualTransformation: VisualTransformation = VisualTransformation.None,
    isError: Boolean = false,
    errorMessage: String? = null,
    shakeTrigger: Int = 0,
) {
    var focused by remember { mutableStateOf(false) }
    val shakeX = remember { Animatable(0f) }
    val reduced = isReducedMotion()

    LaunchedEffect(shakeTrigger) {
        // The shake and the focus scale-up are decorative motion; both are
        // skipped under reduced motion (the error text still appears).
        if (shakeTrigger > 0 && !reduced) {
            shakeX.animateTo(
                targetValue = 0f,
                animationSpec = keyframes {
                    durationMillis = SHAKE_MS
                    -12f at 60
                    10f at 120
                    -8f at 180
                    5f at 240
                    0f at SHAKE_MS
                },
            )
        }
    }

    val focusScale by animateFloatAsState(
        targetValue = if (focused && !reduced) 1.02f else 1f,
        animationSpec = motionSpec(
            tween(durationMillis = DiasMotion.EnterSm, easing = DiasEasing.Standard),
        ),
        label = "fieldFocusScale",
    )

    Column(modifier = modifier) {
        OutlinedTextField(
            value = value,
            onValueChange = onValueChange,
            label = label,
            placeholder = placeholder,
            singleLine = singleLine,
            keyboardOptions = keyboardOptions,
            visualTransformation = visualTransformation,
            isError = isError,
            modifier = Modifier
                .fillMaxWidth()
                .offset { IntOffset(shakeX.value.roundToInt(), 0) }
                .graphicsLayer {
                    scaleX = focusScale
                    scaleY = focusScale
                }
                .onFocusChanged { focused = it.isFocused },
        )
        AnimatedVisibility(
            visible = isError && errorMessage != null,
            enter = fadeIn(
                animationSpec = tween(
                    durationMillis = DiasMotion.EnterSm,
                    easing = DiasEasing.Standard,
                ),
            ) + slideInVertically(
                animationSpec = tween(
                    durationMillis = DiasMotion.EnterSm,
                    easing = DiasEasing.Standard,
                ),
            ) { -it / 4 },
            exit = fadeOut(
                animationSpec = tween(
                    durationMillis = DiasMotion.ExitSm,
                    easing = DiasEasing.Exit,
                ),
            ),
            label = "fieldError",
        ) {
            Text(
                text = errorMessage.orEmpty(),
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.padding(start = 16.dp, top = 4.dp),
            )
        }
    }
}

/** Lightweight client-side check that the entered text looks like a server address. */
private fun isValidServerUrl(raw: String): Boolean {
    val trimmed = raw.trim()
    if (trimmed.isEmpty()) return false
    val withoutScheme = trimmed.substringAfter("://", trimmed)
    val host = withoutScheme.substringBefore(":").substringBefore("/")
    if (host.isEmpty()) return false
    return host.contains(".") ||
        host.equals("localhost", ignoreCase = true) ||
        host.matches(Regex("^\\d{1,3}(\\.\\d{1,3}){3}\$"))
}

/** Step 0: Diasi illustration, title, short description, single CTA. */
@Composable
private fun WelcomeStep(onNext: () -> Unit) {
    StepEntrance {
        Column(
            modifier = Modifier.fillMaxSize(),
            verticalArrangement = Arrangement.Center,
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            // Diasi, the Dias mascot, introduces the wizard.
            DiasiAvatar(size = 96.dp)
            Spacer(Modifier.height(16.dp))
            Text("Dias", style = MaterialTheme.typography.displayMedium)
            Spacer(Modifier.height(4.dp))
            Text(
                "Meet Diasi",
                style = MaterialTheme.typography.titleMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(12.dp))
            Text(
                "Your AI agent harness — chat, tools, memory and automations, " +
                    "powered by your own LLM provider.",
                style = MaterialTheme.typography.bodyLarge,
            )
            Spacer(Modifier.height(32.dp))
            WizardButton(onClick = onNext, primary = true, modifier = Modifier.fillMaxWidth()) {
                Text("Get Started")
            }
        }
    }
}

/**
 * Step 1 (Đăng nhập): enter the server address + its API token, verify both,
 * continue once they pass. `/api/health` needs no token, so a passing health
 * check alone proves nothing about auth — the follow-up `bots()` call (a
 * token-protected endpoint) is what actually validates the token.
 */
@Composable
private fun ServerStep(
    repo: SettingsRepository,
    apiFactory: (String, String?) -> DiasApiService,
    onNext: (verifiedUrl: String, verifiedToken: String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val storedUrl by repo.serverUrl.collectAsStateWithLifecycle(initialValue = DEFAULT_SERVER_URL)
    val storedToken by repo.apiToken.collectAsStateWithLifecycle(initialValue = null)
    var url by remember(storedUrl) { mutableStateOf(storedUrl) }
    var token by remember(storedToken) { mutableStateOf(storedToken ?: "") }
    var check by remember { mutableStateOf<ConnCheck>(ConnCheck.Idle) }
    var urlError by remember { mutableStateOf<String?>(null) }
    var shakeTrigger by remember { mutableStateOf(0) }

    StepEntrance {
        Column(modifier = Modifier.fillMaxSize()) {
            Text("Kết nối máy chủ", style = MaterialTheme.typography.headlineSmall)
            Spacer(Modifier.height(8.dp))
            Text(
                "Nhập địa chỉ máy chạy Dias và token của máy chủ đó.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(16.dp))

            AnimatedTextField(
                value = url,
                onValueChange = {
                    url = it
                    urlError = null
                },
                label = { Text("Địa chỉ máy chủ") },
                placeholder = { Text(DEFAULT_SERVER_URL) },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
                isError = urlError != null,
                errorMessage = urlError,
                shakeTrigger = shakeTrigger,
                modifier = Modifier.fillMaxWidth(),
            )
            Spacer(Modifier.height(12.dp))

            AnimatedTextField(
                value = token,
                onValueChange = { token = it },
                label = { Text("Token") },
                placeholder = { Text("Trong file .api_token của máy chủ") },
                singleLine = true,
                visualTransformation = PasswordVisualTransformation(),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                modifier = Modifier.fillMaxWidth(),
            )
            Spacer(Modifier.height(12.dp))

            WizardButton(
                onClick = {
                    if (!isValidServerUrl(url)) {
                        urlError = "Nhập địa chỉ máy chủ hợp lệ, ví dụ 192.168.1.10:18080"
                        shakeTrigger++
                        return@WizardButton
                    }
                    val normalized = url.normalizeBaseUrl()
                    val testedToken = token.trim()
                    check = ConnCheck.Checking
                    scope.launch {
                        val api = apiFactory(normalized, testedToken.ifBlank { null })
                        check = when (val healthResult = safeCall { api.health() }) {
                            is ApiResult.Failure -> ConnCheck.Done(
                                ok = false,
                                message = "Không tới được máy chủ — kiểm tra địa chỉ và mạng.",
                                testedUrl = normalized,
                                testedToken = testedToken,
                            )
                            is ApiResult.Success -> {
                                val health = healthResult.value
                                if (health.status != "ok") {
                                    ConnCheck.Done(
                                        ok = false,
                                        message = "Máy chủ trả lỗi — kiểm tra rồi thử lại.",
                                        testedUrl = normalized,
                                        testedToken = testedToken,
                                    )
                                } else {
                                    when (val botsResult = safeCall { api.bots() }) {
                                        is ApiResult.Success -> ConnCheck.Done(
                                            ok = true,
                                            message = "Đã kết nối — máy chủ v${health.version ?: "?"}",
                                            testedUrl = normalized,
                                            testedToken = testedToken,
                                        )
                                        is ApiResult.Failure -> {
                                            val code =
                                                (botsResult.error as? HttpException)?.code()
                                            ConnCheck.Done(
                                                ok = false,
                                                message = if (code == 401) {
                                                    "Token chưa đúng — kiểm tra lại token " +
                                                        "trong file .api_token."
                                                } else {
                                                    "Máy chủ trả lỗi — kiểm tra rồi thử lại."
                                                },
                                                testedUrl = normalized,
                                                testedToken = testedToken,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
                enabled = check !is ConnCheck.Checking,
            ) {
                if (check is ConnCheck.Checking) {
                    CircularProgressIndicator(
                        modifier = Modifier.padding(end = 8.dp),
                        strokeWidth = 2.dp,
                    )
                }
                Text("Kiểm tra kết nối")
            }

            Spacer(Modifier.height(8.dp))
            when (val c = check) {
                is ConnCheck.Idle -> Unit
                is ConnCheck.Checking -> Text("Đang kiểm tra…", style = MaterialTheme.typography.bodyMedium)
                is ConnCheck.Done -> Row(verticalAlignment = Alignment.CenterVertically) {
                    Icon(
                        imageVector = if (c.ok) Icons.Filled.CheckCircle else Icons.Filled.Error,
                        contentDescription = null,
                        tint = if (c.ok) DiasSuccess
                        else MaterialTheme.colorScheme.error,
                    )
                    Spacer(Modifier.width(8.dp))
                    Text(
                        c.message,
                        style = MaterialTheme.typography.bodyMedium,
                        color = if (c.ok) MaterialTheme.colorScheme.onSurface
                        else MaterialTheme.colorScheme.error,
                    )
                }
            }

            Spacer(Modifier.weight(1f))

            // Enabled only after a successful check against the current
            // (normalized) URL and the current token input.
            val done = check as? ConnCheck.Done
            val canContinue = done != null && done.ok &&
                done.testedUrl == url.normalizeBaseUrl() &&
                done.testedToken == token.trim()
            WizardButton(
                onClick = { onNext(url.normalizeBaseUrl(), token.trim()) },
                enabled = canContinue,
                primary = true,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text("Tiếp tục")
            }
        }
    }
}

/**
 * Step 2: pick a provider, then "Save & Test" posts the API key to
 * POST /api/providers/config and re-reads GET /api/providers to confirm the
 * backend stored it. Ollama needs no key, so it just records the selection.
 */
@Composable
private fun ProviderStep(
    repo: SettingsRepository,
    apiFactory: (String, String?) -> DiasApiService,
    onComplete: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val baseUrl by repo.serverUrl.collectAsStateWithLifecycle(initialValue = DEFAULT_SERVER_URL)
    val token by repo.apiToken.collectAsStateWithLifecycle(initialValue = null)
    // Rebuild the client if the stored URL/token changes (should not mid-wizard, but safe).
    val api = remember(baseUrl, token) { apiFactory(baseUrl, token) }

    var providers by remember { mutableStateOf<List<UiProvider>>(PROVIDER_CATALOG) }
    var loading by remember { mutableStateOf(true) }
    var fetchError by remember { mutableStateOf<String?>(null) }
    var selected by remember { mutableStateOf<String?>(null) }
    var apiKey by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var statusMessage by remember { mutableStateOf<String?>(null) }
    var providerReady by remember { mutableStateOf(false) }
    var keyError by remember { mutableStateOf<String?>(null) }
    var keyShakeTrigger by remember { mutableStateOf(0) }

    /** Merges backend state (has_key / active provider) into the static catalog. */
    suspend fun refreshProviders() {
        when (val result = safeCall { api.providers() }) {
            is ApiResult.Success -> {
                val response = result.value
                val infoById = response.providers.associateBy { it.id }
                providers = PROVIDER_CATALOG.map { ui ->
                    val info = infoById[ui.id]
                    ui.copy(
                        hasKey = info?.hasKey ?: false,
                        isActive = info?.isActive(response.activeId) ?: false,
                    )
                }
                fetchError = null
                response.activeId?.let { activeId ->
                    if (PROVIDER_CATALOG.any { it.id == activeId }) selected = activeId
                }
            }
            is ApiResult.Failure -> fetchError = result.message
        }
    }

    LaunchedEffect(Unit) {
        refreshProviders()
        loading = false
    }

    StepEntrance {
        Column(modifier = Modifier.fillMaxSize()) {
            Text("Choose your AI provider", style = MaterialTheme.typography.headlineSmall)
            Spacer(Modifier.height(8.dp))
            Text(
                "Pick the LLM provider Dias will use. Keys are stored on your backend only.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(12.dp))

            if (loading) {
                // Skeleton provider cards while the backend status loads —
                // a bare centered spinner was the whole feedback before
                // (the pattern the desktop wave removed). Same `loading`
                // semantics; the in-button spinners elsewhere stay.
                Column(
                    modifier = Modifier.weight(1f).fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    repeat(4) {
                        ShimmerBox(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(64.dp),
                        )
                    }
                }
            } else {
                if (fetchError != null) {
                    Text(
                        "Could not load provider status from the backend: $fetchError. " +
                            "You can still pick a provider below.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error,
                    )
                    Spacer(Modifier.height(8.dp))
                }
                LazyColumn(
                    modifier = Modifier.weight(1f).fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    items(providers, key = { it.id }) { provider ->
                        ProviderCard(
                            provider = provider,
                            isSelected = selected == provider.id,
                            onSelect = {
                                selected = provider.id
                                apiKey = ""
                                statusMessage = null
                                keyError = null
                                providerReady = provider.id == "ollama"
                            },
                        )
                    }
                }
            }

            val selectedProvider = providers.firstOrNull { it.id == selected }
            val needsKey = selectedProvider != null && selectedProvider.id != "ollama"

            if (needsKey) {
                Spacer(Modifier.height(12.dp))
                AnimatedTextField(
                    value = apiKey,
                    onValueChange = {
                        apiKey = it
                        keyError = null
                    },
                    label = { Text("API key") },
                    placeholder = { Text(selectedProvider?.hint ?: "") },
                    singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                    isError = keyError != null,
                    errorMessage = keyError,
                    shakeTrigger = keyShakeTrigger,
                    modifier = Modifier.fillMaxWidth(),
                )
                Spacer(Modifier.height(8.dp))
                WizardButton(
                    onClick = {
                        val providerId = selected ?: return@WizardButton
                        busy = true
                        statusMessage = null
                        keyError = null
                        providerReady = false
                        scope.launch {
                            val saveResult = safeCall {
                                api.saveProvider(
                                    ProviderConfigRequest(
                                        providerId = providerId,
                                        apiKey = apiKey.trim(),
                                    ),
                                )
                            }
                            when (saveResult) {
                                is ApiResult.Success -> {
                                    // Persist the choice locally, then re-read the
                                    // backend to confirm the key landed.
                                    repo.setProviderId(providerId)
                                    refreshProviders()
                                    val stored = providers.firstOrNull { it.id == providerId }
                                    providerReady = stored?.hasKey == true
                                    if (providerReady) {
                                        statusMessage = "Saved. The backend reports an API key on file " +
                                            "for ${stored?.name ?: providerId}."
                                    } else {
                                        statusMessage = "Saved, but the backend does not report a key " +
                                            "for ${stored?.name ?: providerId} — try again."
                                        keyError = "The backend did not confirm the key — try again."
                                        keyShakeTrigger++
                                    }
                                }
                                is ApiResult.Failure -> {
                                    statusMessage = "Could not save the key: ${saveResult.message}"
                                    keyError = "Could not save the key — check it and try again."
                                    keyShakeTrigger++
                                }
                            }
                            busy = false
                        }
                    },
                    enabled = !busy && apiKey.isNotBlank(),
                ) {
                    if (busy) {
                        CircularProgressIndicator(
                            modifier = Modifier.padding(end = 8.dp),
                            strokeWidth = 2.dp,
                        )
                    }
                    Text("Save & Test")
                }
            }

            statusMessage?.let {
                Spacer(Modifier.height(8.dp))
                Text(
                    it,
                    style = MaterialTheme.typography.bodySmall,
                    color = if (providerReady) DiasSuccess
                    else MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }

            Spacer(Modifier.height(12.dp))
            WizardButton(
                onClick = {
                    val providerId = selected ?: return@WizardButton
                    scope.launch {
                        // Ollama needs no key: just persist the selection here.
                        if (providerId == "ollama") repo.setProviderId(providerId)
                        onComplete()
                    }
                },
                enabled = selected != null && (selected == "ollama" || providerReady),
                primary = true,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text("Finish")
            }
        }
    }
}

/** Single selectable provider row with key/active badges. */
@Composable
private fun ProviderCard(
    provider: UiProvider,
    isSelected: Boolean,
    onSelect: () -> Unit,
) {
    val containerColor by animateColorAsState(
        targetValue = if (isSelected) MaterialTheme.colorScheme.primaryContainer
        else MaterialTheme.colorScheme.surfaceVariant,
        animationSpec = motionSpec(
            tween(durationMillis = DiasMotion.EnterSm, easing = DiasEasing.Standard),
        ),
        label = "providerCardColor",
    )
    Card(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onSelect),
        colors = CardDefaults.cardColors(containerColor = containerColor),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth().padding(12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            RadioButton(selected = isSelected, onClick = onSelect)
            Spacer(Modifier.width(8.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(provider.name, style = MaterialTheme.typography.titleMedium)
                Text(
                    provider.hint,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            if (provider.isActive) {
                Text(
                    "active",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.primary,
                )
            } else if (provider.hasKey) {
                Text(
                    "key saved",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}
