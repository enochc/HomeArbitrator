// "HomeVoice LLM": runs llama-server on the NXP EVK as a foreground service
// that starts at boot and restarts it if it stops. Installed on the EVK, not
// the phone. See evk/llm-setup.sh.
import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Real addresses never go in the repo. They come from local.properties
// (gitignored) or -P flags, e.g. homevoice.llmPort=<port>.
val localProps = Properties().apply {
    rootProject.file("local.properties").takeIf { it.exists() }?.inputStream()?.use { load(it) }
}
fun localSetting(key: String): String =
    (project.findProperty(key) as String?) ?: localProps.getProperty(key) ?: ""

val llmPort = localSetting("homevoice.llmPort")

android {
    namespace = "com.enoch.homevoice.evk"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.enoch.homevoice.evk"
        minSdk = 33 // the EVK runs Android 13
        targetSdk = 34
        versionCode = 2
        versionName = "0.2"
        ndk { abiFilters += "arm64-v8a" }
        buildConfigField("int", "LLM_PORT", llmPort.ifEmpty { "0" })
    }
    buildFeatures { buildConfig = true }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }

    // llama-server ships as a "native library" because Android only lets apps
    // run executables from their own native library folder. Extracting it
    // (legacy packaging) puts a real, executable file there.
    sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.dir("llamaLibs"))
    packaging { jniLibs { useLegacyPackaging = true } }
}

// Copy evk/bin/llama-server (built by llm-setup.sh, kept out of git) into the
// APK as lib/arm64-v8a/libllama_server.so.
val copyLlamaServer by tasks.registering(Copy::class) {
    val bin = file("bin/llama-server")
    doFirst {
        check(bin.exists()) { "evk/bin/llama-server is missing. Run evk/llm-setup.sh build first." }
    }
    from(bin)
    rename { "libllama_server.so" }
    into(layout.buildDirectory.dir("llamaLibs/arm64-v8a"))
}
tasks.named("preBuild") {
    dependsOn(copyLlamaServer)
    doFirst {
        check(llmPort.toIntOrNull() != null) {
            "Set homevoice.llmPort (llama-server's port) in local.properties or pass -Phomevoice.llmPort=<port>."
        }
    }
}
