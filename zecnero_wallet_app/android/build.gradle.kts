allprojects {
    repositories {
        google()
        mavenCentral()
    }
}

val newBuildDir: Directory =
    rootProject.layout.buildDirectory
        .dir("../../build")
        .get()
rootProject.layout.buildDirectory.value(newBuildDir)

subprojects {
    val newSubprojectBuildDir: Directory = newBuildDir.dir(project.name)
    project.layout.buildDirectory.value(newSubprojectBuildDir)
}
subprojects {
    project.evaluationDependsOn(":app")
}

tasks.register<Delete>("clean") {
    delete(rootProject.layout.buildDirectory)
}

// Android Lint's release vital check crashes on the file_selector_android plugin
// (NoSuchMethodError in lint's documentation parser). Flutter's own template uses
// the same toolchain (AGP 9.3.1, Kotlin 2.4.20, Gradle 9.5.0), so this is an
// upstream combination issue, not a defect in our code or in the plugin.
// Skip only that check on plugin modules. The app module keeps full lint.
// Remove this block when a Flutter template upgrade or an updated plugin
// passes lintVitalAnalyzeRelease without it. Re-check on each Flutter upgrade.
subprojects {
    if (name != "app") {
        tasks.matching { it.name.startsWith("lintVital") }.configureEach {
            enabled = false
        }
    }
}