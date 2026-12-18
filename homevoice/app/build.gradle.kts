plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

// Real addresses never go in the repo. They come from local.properties
// (gitignored) or -P flags, e.g. homevoice.serverUrl=https://<host>:<port>.
val localProps = java.util.Properties().apply {
    rootProject.file("local.properties").takeIf { it.exists() }?.inputStream()?.use { load(it) }
}
fun localSetting(key: String): String =
    (project.findProperty(key) as String?) ?: localProps.getProperty(key) ?: ""

android {
    namespace = "com.enoch.homevoice"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.enoch.homevoice"
        minSdk = 28
        targetSdk = 35
        versionCode = 1
        versionName = "0.1"
        // Empty when unset: enter the server in Settings instead.
        buildConfigField("String", "DEFAULT_URL", "\"${localSetting("homevoice.serverUrl")}\"")
        buildConfigField("String", "HA_URL", "\"${localSetting("homevoice.haUrl")}\"")
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    // Ships home-assistant/arrive-leave.yaml so the Home & Away screen can
    // copy the automations.
    sourceSets["main"].assets.srcDir("../home-assistant")
}

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2025.05.01")
    implementation(composeBom)
    implementation("androidx.core:core-ktx:1.16.0")
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.9.0")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.9.0")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-core")
    implementation("androidx.compose.ui:ui")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    testImplementation("junit:junit:4.13.2")
}
