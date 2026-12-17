package com.theowlops.dias

import android.animation.Animator
import android.animation.AnimatorListenerAdapter
import android.animation.ObjectAnimator
import android.os.Bundle
import android.provider.Settings
import android.view.View
import android.view.animation.AccelerateInterpolator
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.theowlops.dias.api.DiasApiClient
import com.theowlops.dias.data.DEFAULT_SERVER_URL
import com.theowlops.dias.data.SettingsRepository

/**
 * Single-activity host. Reads the backend server URL from [SettingsRepository]
 * and builds the [DiasApiService] once per URL change.
 */
class MainActivity : ComponentActivity() {

    private lateinit var settingsRepository: SettingsRepository

    override fun onCreate(savedInstanceState: Bundle?) {
        // Launch screen (Theme.Dias.Splash): must be installed before
        // super.onCreate. No keep-on-screen condition — the splash leaves
        // as soon as the first frame is ready, never blocking the app.
        val splashScreen = installSplashScreen()
        super.onCreate(savedInstanceState)
        // Exit mirrors the PWA launch rhythm: the whole splash fades out
        // over 280ms (accelerate) while the mark zooms slightly forward
        // (1 -> 1.06). If the system animator scale is 0 (reduced motion),
        // remove the splash at once with no animation.
        splashScreen.setOnExitAnimationListener { provider ->
            val animatorScale = Settings.Global.getFloat(
                contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f,
            )
            if (animatorScale == 0f) {
                provider.remove()
                return@setOnExitAnimationListener
            }
            provider.iconView.animate()
                .scaleX(1.06f).scaleY(1.06f)
                .setDuration(280)
                .setInterpolator(AccelerateInterpolator())
                .start()
            ObjectAnimator.ofFloat(provider.view, View.ALPHA, 1f, 0f).apply {
                duration = 280
                interpolator = AccelerateInterpolator()
                addListener(object : AnimatorListenerAdapter() {
                    override fun onAnimationEnd(animation: Animator) = provider.remove()
                })
                start()
            }
        }
        // Draw edge-to-edge behind the status and navigation bars; Material3
        // Scaffold consumes window insets via its innerPadding, so content
        // stays clear of system bars.
        enableEdgeToEdge()
        settingsRepository = SettingsRepository(applicationContext)

        setContent {
            val serverUrl by settingsRepository.serverUrl
                .collectAsStateWithLifecycle(initialValue = DEFAULT_SERVER_URL)
            val apiToken by settingsRepository.apiToken
                .collectAsStateWithLifecycle(initialValue = null)
            val api = remember(serverUrl, apiToken) { DiasApiClient.create(serverUrl, apiToken) }

            CompositionLocalProvider(
                LocalDiasApi provides api,
                LocalSettingsRepository provides settingsRepository,
            ) {
                DiasApp()
            }
        }
    }
}
