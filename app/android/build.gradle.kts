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

// Some plugins (file_picker -> flutter_plugin_android_lifecycle) require a newer compileSdk
// than Flutter's default (34). Flutter sets each plugin's compileSdk during evaluation; this
// afterEvaluate runs right after, overriding it to 36. It is registered BEFORE the
// evaluationDependsOn block below so it is in place before any subproject is evaluated.
subprojects {
    afterEvaluate {
        val androidExt = project.extensions.findByName("android")
        if (androidExt is com.android.build.gradle.BaseExtension) {
            androidExt.compileSdkVersion(36)
            // Plugins' C/C++ (flutter_zxing) compiles from ~/.pub-cache, and a debug build keeps
            // assert()'s __FILE__: map the builder's home out (install-android-app.sh checks).
            val map = "-ffile-prefix-map=${System.getProperty("user.home")}=/home"
            androidExt.defaultConfig.externalNativeBuild.cmake.cFlags(map)
            androidExt.defaultConfig.externalNativeBuild.cmake.cppFlags(map)
        }
    }
}

subprojects {
    project.evaluationDependsOn(":app")
}

tasks.register<Delete>("clean") {
    delete(rootProject.layout.buildDirectory)
}
