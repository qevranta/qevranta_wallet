import java.util.Properties
import java.io.FileInputStream

plugins {
    id("com.android.application")
    id("dev.flutter.flutter-gradle-plugin")
}

// Release signing: read from git-ignored android/key.properties.
// Fail closed: a release build REFUSES to sign if the file or keystore
// is missing — never silently falls back to the debug key.
val keystoreProperties = Properties()
val keystorePropertiesFile = rootProject.file("key.properties")

android {
    namespace = "net.qevranta.wallet"
    compileSdk = flutter.compileSdkVersion
    // Pinned to the NDK that produced libtor_embedded.a, so one toolchain
    // links the entire app. flutter.ndkVersion can resolve to 27.x.
    ndkVersion = "28.2.13676358"

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        // Permanent install identity (reverse-DNS of qevranta.net).
        // Do NOT change after first release.
        applicationId = "net.qevranta.wallet"
        minSdk = flutter.minSdkVersion
        // arm64 devices and x86_64 emulators: the tor-embedded staticlib is
        // cross-compiled for aarch64; x86_64 is kept for emulator testing.
        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
        targetSdk = flutter.targetSdkVersion
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    buildTypes {
        release {
            if (keystorePropertiesFile.exists()) {
                keystoreProperties.load(FileInputStream(keystorePropertiesFile))
                val storeFilePath = keystoreProperties["storeFile"] as String?
                if (storeFilePath.isNullOrBlank()) {
                    throw GradleException(
                        "key.properties exists but 'storeFile' is empty. " +
                        "Release builds must be signed with the Qevranta release key."
                    )
                }
                val storeFileForBuild = rootProject.file(storeFilePath)
                if (!storeFileForBuild.exists()) {
                    throw GradleException(
                        "Release keystore not found at '${storeFileForBuild.absolutePath}'. " +
                        "Release builds must be signed with the Qevranta release key."
                    )
                }
                signingConfig = signingConfigs.create("release") {
                    storeFile = storeFileForBuild
                    storePassword = keystoreProperties["storePassword"] as String?
                    keyAlias = keystoreProperties["keyAlias"] as String?
                    keyPassword = keystoreProperties["keyPassword"] as String?
                }
            } else {
                throw GradleException(
                    "key.properties not found at '${keystorePropertiesFile.absolutePath}'. " +
                    "Release builds are not signed with the debug key. " +
                    "See flutter.dev/to/reference-keystore to create one (keep it out of git)."
                )
            }
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}
