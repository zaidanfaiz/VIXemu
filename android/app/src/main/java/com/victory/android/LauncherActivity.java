package com.victory.android;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.ApplicationExitInfo;
import android.app.NativeActivity;
import android.content.ContentValues;
import android.content.Intent;
import android.content.pm.FeatureInfo;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Outline;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.StatFs;
import android.provider.DocumentsContract;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import android.provider.Settings;
import android.system.Os;
import android.system.OsConstants;
import android.text.TextUtils;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.ViewOutlineProvider;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.HorizontalScrollView;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;
import android.widget.Toast;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.text.SimpleDateFormat;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.Date;
import java.util.HashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.zip.ZipEntry;
import java.util.zip.ZipInputStream;

/**
 * VIXemu Console Launcher (PS5 / SteamOS Big Picture aesthetic).
 *
 * - Full-bleed dynamic game cover backdrop with obsidian vignette
 * - Floating glass top bar with crisp white-pill tab switcher (Games | Settings | About)
 * - Split hero showcase + elevated poster carousel with local folder cover art
 * - Two-column landscape Settings (Turnip .zip driver extractor, FEXCore JIT, Live Logs + Download)
 * - Two-column About & real hardware telemetry
 */
public class LauncherActivity extends Activity {

    private static final int REQ_PICK_GAME_FOLDER = 1001;
    private static final int REQ_PICK_DRIVER = 1002;
    private static final int REQ_EXPORT_LOG_DOC = 1003;
    private static final String SYSTEM_DRIVER = "System Adreno Vulkan (Default)";
    private static final String GITHUB_URL = "https://github.com/zaidanfaiz/VIXemu";

    // Refined obsidian + frosted glass console palette
    private static final int COL_BG = 0xFF07090E;
    private static final int COL_GLASS = 0xCC111622;
    private static final int COL_GLASS_LIGHT = 0xD9181F30;
    private static final int COL_BORDER = 0x2EFFFFFF;
    private static final int COL_BORDER_STRONG = 0x55FFFFFF;
    private static final int COL_WHITE = 0xFFFFFFFF;
    private static final int COL_DARK_INK = 0xFF070A10;
    private static final int COL_SUBTEXT = 0xFFB0BACB;
    private static final int COL_MUTED = 0xFF7B879C;
    private static final int COL_ACCENT = 0xFF60A5FA;
    private static final int COL_OK = 0xFF34D399;
    private static final int COL_WARN = 0xFFFBBF24;

    private enum Tab { GAMES, SETTINGS, ABOUT }

    private static class GameEntry {
        String title;
        File folder;
        File exe;
        File coverImage;
        int assetCount;
        long exeBytes;
        boolean peValid;
    }

    private File victoryDir;
    private File titlesDir;
    private File driversDir;
    private File configFile;
    private File logFile;

    private Tab currentTab = Tab.GAMES;
    private final Set<String> registeredFolders = new LinkedHashSet<>();
    private final Map<String, Bitmap> coverCache = new HashMap<>();

    private String selectedGameDir = "";
    private String selectedExePath = "";
    private String selectedDriver = SYSTEM_DRIVER;
    private String selectedDriverSo = "";
    private boolean fexMultiblock = true;

    // Root dynamic backdrop + nav tabs + body container
    private ImageView backdropImage;
    private TextView tabGamesBtn;
    private TextView tabSettingsBtn;
    private TextView tabAboutBtn;
    private LinearLayout contentContainer;

    // Hardware telemetry
    private long pageSizeBytes;
    private double totalRamGb;
    private double availRamGb;
    private double totalStorageGb;
    private double freeStorageGb;
    private int cpuCores;
    private String vulkanVersionStr;
    private int vulkanMajor;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS);
        getWindow().setStatusBarColor(COL_BG);
        getWindow().setNavigationBarColor(COL_BG);

        victoryDir = new File(getFilesDir(), "victory");
        titlesDir = new File(victoryDir, "titles");
        driversDir = new File(victoryDir, "drivers");
        configFile = new File(victoryDir, "launcher.cfg");
        logFile = new File(victoryDir, "vixemu.log");
        //noinspection ResultOfMethodCallIgnored
        titlesDir.mkdirs();
        //noinspection ResultOfMethodCallIgnored
        driversDir.mkdirs();

        installJavaCrashLogger();
        loadSavedConfig();
        probeHardwareSpecs();
        setContentView(buildRootShell());
        renderCurrentTab();
    }

    @Override
    protected void onResume() {
        super.onResume();
        probeHardwareSpecs();
        renderCurrentTab();
    }

    private void installJavaCrashLogger() {
        final Thread.UncaughtExceptionHandler prev = Thread.getDefaultUncaughtExceptionHandler();
        Thread.setDefaultUncaughtExceptionHandler((t, e) -> {
            appendLauncherLog("JAVA CRASH on " + t.getName() + ": " + e.getClass().getName() + ": " + e.getMessage());
            if (prev != null) prev.uncaughtException(t, e);
        });
    }

    // -------------------------------------------------------------------------
    // Root shell: full-bleed artwork backdrop + floating glass header + viewport
    // -------------------------------------------------------------------------

    private View buildRootShell() {
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(COL_BG);

        // 1. Full-bleed background artwork layer
        backdropImage = new ImageView(this);
        backdropImage.setScaleType(ImageView.ScaleType.CENTER_CROP);
        backdropImage.setAlpha(0.42f);
        root.addView(backdropImage, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        // 2. Smooth dark obsidian vignette overlay
        View vignette = new View(this);
        GradientDrawable scrim = new GradientDrawable(
                GradientDrawable.Orientation.TOP_BOTTOM,
                new int[] { 0xB807090E, 0xCC07090E, 0xF507090E, 0xFF07090E });
        vignette.setBackground(scrim);
        root.addView(vignette, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        // 3. Foreground UI column
        LinearLayout fg = new LinearLayout(this);
        fg.setOrientation(LinearLayout.VERTICAL);

        // Floating glass top navigation bar
        LinearLayout headerWrap = new LinearLayout(this);
        headerWrap.setPadding(dp(22), dp(14), dp(22), dp(6));

        LinearLayout topBar = new LinearLayout(this);
        topBar.setOrientation(LinearLayout.HORIZONTAL);
        topBar.setGravity(Gravity.CENTER_VERTICAL);
        topBar.setBackground(roundedRect(COL_GLASS, COL_BORDER, dp(16)));
        topBar.setPadding(dp(16), dp(8), dp(12), dp(8));
        topBar.setElevation(dp(8));

        // Left: wordmark + live chip
        LinearLayout brand = new LinearLayout(this);
        brand.setOrientation(LinearLayout.HORIZONTAL);
        brand.setGravity(Gravity.CENTER_VERTICAL);

        TextView brandWord = new TextView(this);
        brandWord.setText("VIXEMU");
        brandWord.setTextColor(COL_WHITE);
        brandWord.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16);
        brandWord.setLetterSpacing(0.12f);
        brandWord.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        brand.addView(brandWord);

        TextView hwPill = new TextView(this);
        hwPill.setText(String.format(Locale.US, "FEX · %s · %dK",
                vulkanVersionStr.replace("Vulkan ", "VK"), pageSizeBytes / 1024));
        hwPill.setTextColor(COL_SUBTEXT);
        hwPill.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10);
        hwPill.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        hwPill.setBackground(roundedRect(0x33FFFFFF, 0, dp(20)));
        hwPill.setPadding(dp(9), dp(3), dp(9), dp(3));
        LinearLayout.LayoutParams pillLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        pillLp.leftMargin = dp(10);
        brand.addView(hwPill, pillLp);

        topBar.addView(brand, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        // Center/Right: PS5-style pill navigation tabs
        LinearLayout tabStrip = new LinearLayout(this);
        tabStrip.setOrientation(LinearLayout.HORIZONTAL);
        tabStrip.setGravity(Gravity.CENTER_VERTICAL);

        tabGamesBtn = makeTopTab("Games", Tab.GAMES);
        tabSettingsBtn = makeTopTab("Settings", Tab.SETTINGS);
        tabAboutBtn = makeTopTab("About", Tab.ABOUT);
        tabStrip.addView(tabGamesBtn);
        tabStrip.addView(tabSettingsBtn);
        tabStrip.addView(tabAboutBtn);
        topBar.addView(tabStrip);

        headerWrap.addView(topBar, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));
        fg.addView(headerWrap, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        // Scrollable viewport
        ScrollView scroll = new ScrollView(this);
        scroll.setFillViewport(true);
        scroll.setVerticalScrollBarEnabled(false);

        contentContainer = new LinearLayout(this);
        contentContainer.setOrientation(LinearLayout.VERTICAL);
        contentContainer.setPadding(dp(22), dp(10), dp(22), dp(24));
        scroll.addView(contentContainer, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        fg.addView(scroll, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f));
        root.addView(fg, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        return root;
    }

    private TextView makeTopTab(String label, final Tab target) {
        TextView tv = new TextView(this);
        tv.setText(label);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        tv.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        tv.setPadding(dp(16), dp(7), dp(16), dp(7));
        tv.setGravity(Gravity.CENTER);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.leftMargin = dp(4);
        tv.setLayoutParams(lp);
        tv.setOnClickListener(v -> {
            currentTab = target;
            renderCurrentTab();
        });
        return tv;
    }

    private void updateTabStyles() {
        styleTab(tabGamesBtn, currentTab == Tab.GAMES);
        styleTab(tabSettingsBtn, currentTab == Tab.SETTINGS);
        styleTab(tabAboutBtn, currentTab == Tab.ABOUT);
    }

    private void styleTab(TextView tv, boolean active) {
        tv.setBackground(active ? roundedRect(COL_WHITE, 0, dp(20)) : null);
        tv.setTextColor(active ? COL_DARK_INK : COL_SUBTEXT);
    }

    private void renderCurrentTab() {
        if (contentContainer == null) return;
        updateTabStyles();
        contentContainer.removeAllViews();
        switch (currentTab) {
            case GAMES:
                renderGamesTab();
                break;
            case SETTINGS:
                renderSettingsTab();
                break;
            case ABOUT:
                renderAboutTab();
                break;
        }
    }

    // -------------------------------------------------------------------------
    // TAB 1: GAMES (PS5-style split showcase + elevated cover poster carousel)
    // -------------------------------------------------------------------------

    private void renderGamesTab() {
        List<GameEntry> games = scanGameLibrary();
        GameEntry selected = resolveSelectedGame(games);

        // Update full-bleed backdrop from selected game's folder artwork
        if (backdropImage != null) {
            Bitmap bg = (selected != null && selected.coverImage != null)
                    ? decodeCoverBitmap(selected.coverImage, 1024) : null;
            backdropImage.setImageBitmap(bg);
        }

        // Storage permission banner (compact glass bar, only when needed)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && !Environment.isExternalStorageManager()) {
            LinearLayout permBar = new LinearLayout(this);
            permBar.setOrientation(LinearLayout.HORIZONTAL);
            permBar.setGravity(Gravity.CENTER_VERTICAL);
            permBar.setBackground(roundedRect(0xCC241C0E, 0x66FBBF24, dp(12)));
            permBar.setPadding(dp(14), dp(8), dp(12), dp(8));

            TextView permTxt = new TextView(this);
            permTxt.setText("Enable All-Files access to mount multi-GB game folders zero-copy as G:\\");
            permTxt.setTextColor(0xFFFDE68A);
            permTxt.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
            permBar.addView(permTxt, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

            TextView grantBtn = makePillButton("Allow", COL_WARN, COL_DARK_INK, 0);
            grantBtn.setOnClickListener(v -> requestAllFilesPermission());
            permBar.addView(grantBtn);

            LinearLayout.LayoutParams pLp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            pLp.bottomMargin = dp(12);
            contentContainer.addView(permBar, pLp);
        }

        // 1. Split Hero Showcase (Cover card left + Title/Meta/PLAY right)
        contentContainer.addView(buildHeroShowcase(selected));

        // 2. Shelf Header
        LinearLayout shelfHeader = new LinearLayout(this);
        shelfHeader.setOrientation(LinearLayout.HORIZONTAL);
        shelfHeader.setGravity(Gravity.CENTER_VERTICAL);
        LinearLayout.LayoutParams shLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        shLp.topMargin = dp(18);
        shLp.bottomMargin = dp(10);

        TextView libTitle = new TextView(this);
        libTitle.setText(String.format(Locale.US, "YOUR LIBRARY  ·  %d", games.size()));
        libTitle.setTextColor(COL_SUBTEXT);
        libTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        libTitle.setLetterSpacing(0.08f);
        libTitle.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        shelfHeader.addView(libTitle, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        TextView addBtn = makePillButton("+ Add Folder", COL_GLASS_LIGHT, COL_WHITE, COL_BORDER);
        addBtn.setOnClickListener(v -> pickGameFolder());
        shelfHeader.addView(addBtn);

        contentContainer.addView(shelfHeader, shLp);

        // 3. Elevated Poster Carousel
        HorizontalScrollView shelf = new HorizontalScrollView(this);
        shelf.setHorizontalScrollBarEnabled(false);

        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setPadding(dp(2), dp(4), dp(2), dp(8));

        for (GameEntry g : games) {
            boolean isSelected = selected != null
                    && selected.folder.getAbsolutePath().equals(g.folder.getAbsolutePath());
            row.addView(buildPosterTile(g, isSelected));
        }
        row.addView(buildAddFolderTile());

        shelf.addView(row);
        contentContainer.addView(shelf, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));
    }

    private View buildHeroShowcase(GameEntry selected) {
        LinearLayout hero = new LinearLayout(this);
        hero.setOrientation(LinearLayout.HORIZONTAL);
        hero.setGravity(Gravity.CENTER_VERTICAL);
        hero.setBackground(roundedRect(COL_GLASS, COL_BORDER, dp(18)));
        hero.setPadding(dp(18), dp(16), dp(18), dp(16));
        hero.setElevation(dp(10));

        // Left: crisp portrait cover art box (108dp x 144dp)
        FrameLayout coverBox = new FrameLayout(this);
        coverBox.setBackground(roundedRect(0xFF0E1320, COL_BORDER, dp(12)));
        clipRounded(coverBox, dp(12));
        coverBox.setElevation(dp(6));

        Bitmap bmp = (selected != null && selected.coverImage != null)
                ? decodeCoverBitmap(selected.coverImage, 480) : null;
        if (bmp != null) {
            ImageView iv = new ImageView(this);
            iv.setImageBitmap(bmp);
            iv.setScaleType(ImageView.ScaleType.CENTER_CROP);
            coverBox.addView(iv, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        } else {
            TextView mono = new TextView(this);
            mono.setText(selected != null ? makeInitials(selected.title) : "VX");
            mono.setTextColor(0xFF475569);
            mono.setTextSize(TypedValue.COMPLEX_UNIT_SP, 30);
            mono.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
            mono.setGravity(Gravity.CENTER);
            coverBox.addView(mono, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        }

        LinearLayout.LayoutParams coverLp = new LinearLayout.LayoutParams(dp(108), dp(144));
        coverLp.rightMargin = dp(18);
        hero.addView(coverBox, coverLp);

        // Right: Title, badges, metadata, and crisp white PLAY CTA
        LinearLayout info = new LinearLayout(this);
        info.setOrientation(LinearLayout.VERTICAL);

        // Status / platform kicker
        TextView kicker = new TextView(this);
        if (selected != null) {
            kicker.setText(selected.peValid ? "XBOX SERIES  ·  X64 PE32+  ·  READY" : "FOLDER MOUNT  ·  G:\\");
            kicker.setTextColor(selected.peValid ? COL_OK : COL_ACCENT);
        } else {
            kicker.setText("FEXCORE ARM64 JIT  ·  VULKAN 1.2");
            kicker.setTextColor(COL_ACCENT);
        }
        kicker.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10);
        kicker.setLetterSpacing(0.08f);
        kicker.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        info.addView(kicker);

        TextView titleTv = new TextView(this);
        titleTv.setText(selected != null ? selected.title : "VIXemu Console Host");
        titleTv.setTextColor(COL_WHITE);
        titleTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 23);
        titleTv.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        titleTv.setMaxLines(1);
        titleTv.setEllipsize(TextUtils.TruncateAt.END);
        LinearLayout.LayoutParams tLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        tLp.topMargin = dp(3);
        info.addView(titleTv, tLp);

        TextView metaTv = new TextView(this);
        if (selected != null) {
            String exeLine = selected.exe != null
                    ? String.format(Locale.US, "%s (%.1f MB)  ·  %d files  ·  %s",
                            selected.exe.getName(),
                            selected.exeBytes / (1024.0 * 1024.0),
                            selected.assetCount,
                            SYSTEM_DRIVER.equals(selectedDriver) ? "Adreno" : selectedDriver)
                    : "No .exe detected in this folder";
            metaTv.setText(exeLine);
        } else {
            metaTv.setText("Add a game folder to mount zero-copy as G:\\, or launch the built-in x86-64 FEXCore self-test.");
        }
        metaTv.setTextColor(COL_SUBTEXT);
        metaTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        metaTv.setMaxLines(2);
        LinearLayout.LayoutParams mLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        mLp.topMargin = dp(4);
        mLp.bottomMargin = dp(14);
        info.addView(metaTv, mLp);

        // Action pills row
        LinearLayout actions = new LinearLayout(this);
        actions.setOrientation(LinearLayout.HORIZONTAL);
        actions.setGravity(Gravity.CENTER_VERTICAL);

        TextView playBtn = makePillButton(selected != null ? "PLAY" : "RUN SELF-TEST", COL_WHITE, COL_DARK_INK, 0);
        playBtn.setPadding(dp(28), dp(10), dp(28), dp(10));
        playBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        playBtn.setLetterSpacing(0.06f);
        playBtn.setOnClickListener(v -> launchRuntime());
        actions.addView(playBtn);

        TextView logBtn = makePillButton("Logs", COL_GLASS_LIGHT, COL_WHITE, COL_BORDER);
        LinearLayout.LayoutParams lbLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lbLp.leftMargin = dp(10);
        logBtn.setOnClickListener(v -> {
            currentTab = Tab.SETTINGS;
            renderCurrentTab();
        });
        actions.addView(logBtn, lbLp);

        if (selected != null) {
            TextView rmBtn = makePillButton("Remove", 0x661E2433, COL_SUBTEXT, COL_BORDER);
            LinearLayout.LayoutParams rmLp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            rmLp.leftMargin = dp(8);
            final String folderPath = selected.folder.getAbsolutePath();
            rmBtn.setOnClickListener(v -> {
                registeredFolders.remove(folderPath);
                if (folderPath.equals(selectedGameDir)) {
                    selectedGameDir = "";
                    selectedExePath = "";
                }
                saveConfig();
                renderCurrentTab();
            });
            actions.addView(rmBtn, rmLp);
        }

        info.addView(actions);
        hero.addView(info, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));
        return hero;
    }

    private View buildPosterTile(final GameEntry g, boolean active) {
        FrameLayout tile = new FrameLayout(this);
        tile.setBackground(roundedRect(0xFF101521, active ? COL_WHITE : COL_BORDER, dp(14)));
        clipRounded(tile, dp(14));
        tile.setElevation(active ? dp(10) : dp(4));

        // Full-bleed poster artwork
        Bitmap bmp = g.coverImage != null ? decodeCoverBitmap(g.coverImage, 420) : null;
        if (bmp != null) {
            ImageView iv = new ImageView(this);
            iv.setImageBitmap(bmp);
            iv.setScaleType(ImageView.ScaleType.CENTER_CROP);
            tile.addView(iv, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        } else {
            TextView mono = new TextView(this);
            mono.setText(makeInitials(g.title));
            mono.setTextColor(0xFF334155);
            mono.setTextSize(TypedValue.COMPLEX_UNIT_SP, 32);
            mono.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
            mono.setGravity(Gravity.CENTER);
            tile.addView(mono, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        }

        // Bottom dark scrim for title legibility
        View scrim = new View(this);
        scrim.setBackground(new GradientDrawable(
                GradientDrawable.Orientation.TOP_BOTTOM,
                new int[] { 0x0007090E, 0x3307090E, 0xE607090E }));
        tile.addView(scrim, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        // Top-right badge
        TextView badge = new TextView(this);
        badge.setText(g.peValid ? "X64" : "DIR");
        badge.setTextColor(g.peValid ? COL_OK : COL_SUBTEXT);
        badge.setTextSize(TypedValue.COMPLEX_UNIT_SP, 9);
        badge.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        badge.setBackground(roundedRect(0xB807090E, COL_BORDER, dp(10)));
        badge.setPadding(dp(7), dp(2), dp(7), dp(2));
        FrameLayout.LayoutParams bLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP | Gravity.END);
        bLp.setMargins(dp(8), dp(8), dp(8), dp(8));
        tile.addView(badge, bLp);

        // Bottom title overlay
        LinearLayout caption = new LinearLayout(this);
        caption.setOrientation(LinearLayout.VERTICAL);
        caption.setPadding(dp(10), dp(8), dp(10), dp(10));

        TextView title = new TextView(this);
        title.setText(g.title);
        title.setTextColor(COL_WHITE);
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        title.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        title.setMaxLines(1);
        title.setEllipsize(TextUtils.TruncateAt.END);
        caption.addView(title);

        TextView sub = new TextView(this);
        sub.setText(g.exe != null ? g.exe.getName() : "No .exe");
        sub.setTextColor(COL_SUBTEXT);
        sub.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10);
        sub.setMaxLines(1);
        sub.setEllipsize(TextUtils.TruncateAt.END);
        caption.addView(sub);

        tile.addView(caption, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM));

        // Crisp active ring border on top
        if (active) {
            View ring = new View(this);
            GradientDrawable stroke = new GradientDrawable();
            stroke.setColor(0x00000000);
            stroke.setCornerRadius(dp(14));
            stroke.setStroke(dp(2), COL_WHITE);
            ring.setBackground(stroke);
            tile.addView(ring, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        }

        tile.setOnClickListener(v -> {
            selectedGameDir = g.folder.getAbsolutePath();
            selectedExePath = g.exe != null ? g.exe.getAbsolutePath() : "";
            saveConfig();
            renderCurrentTab();
        });

        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(dp(134), dp(176));
        lp.rightMargin = dp(12);
        tile.setLayoutParams(lp);
        return tile;
    }

    private View buildAddFolderTile() {
        LinearLayout tile = new LinearLayout(this);
        tile.setOrientation(LinearLayout.VERTICAL);
        tile.setGravity(Gravity.CENTER);
        tile.setBackground(roundedRect(0x66111622, COL_BORDER_STRONG, dp(14)));
        tile.setPadding(dp(12), dp(12), dp(12), dp(12));

        TextView plus = new TextView(this);
        plus.setText("+");
        plus.setTextColor(COL_SUBTEXT);
        plus.setTextSize(TypedValue.COMPLEX_UNIT_SP, 28);
        tile.addView(plus);

        TextView label = new TextView(this);
        label.setText("Add Folder");
        label.setTextColor(COL_SUBTEXT);
        label.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        label.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        tile.addView(label);

        tile.setOnClickListener(v -> pickGameFolder());

        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(dp(116), dp(176));
        tile.setLayoutParams(lp);
        return tile;
    }

    // -------------------------------------------------------------------------
    // TAB 2: SETTINGS (Two-column landscape: Drivers + CPU left | Logs right)
    // -------------------------------------------------------------------------

    private void renderSettingsTab() {
        LinearLayout cols = new LinearLayout(this);
        cols.setOrientation(LinearLayout.HORIZONTAL);

        // Left column: Graphics Driver & FEXCore CPU
        LinearLayout leftCol = new LinearLayout(this);
        leftCol.setOrientation(LinearLayout.VERTICAL);
        LinearLayout.LayoutParams leftLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
        leftLp.rightMargin = dp(14);

        addSectionHeader(leftCol, "Graphics Driver");
        LinearLayout drvCard = makeGlassCard();
        List<String> drivers = listAvailableDrivers();
        for (int i = 0; i < drivers.size(); i++) {
            final String d = drivers.get(i);
            boolean active = d.equals(selectedDriver);
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            row.setGravity(Gravity.CENTER_VERTICAL);
            row.setPadding(dp(14), dp(11), dp(14), dp(11));
            if (active) row.setBackgroundColor(0x22FFFFFF);

            TextView name = new TextView(this);
            name.setText(d);
            name.setTextColor(active ? COL_WHITE : COL_SUBTEXT);
            name.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
            name.setTypeface(Typeface.SANS_SERIF, active ? Typeface.BOLD : Typeface.NORMAL);
            name.setMaxLines(1);
            name.setEllipsize(TextUtils.TruncateAt.END);
            row.addView(name, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

            TextView st = new TextView(this);
            st.setText(active ? "ACTIVE" : "USE");
            st.setTextColor(active ? COL_OK : COL_ACCENT);
            st.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10);
            st.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
            row.addView(st);

            row.setOnClickListener(v -> {
                selectedDriver = d;
                selectedDriverSo = SYSTEM_DRIVER.equals(d) ? "" : findDriverSoFor(d);
                saveConfig();
                renderCurrentTab();
            });
            drvCard.addView(row);
            if (i + 1 < drivers.size()) addHairline(drvCard);
        }
        addHairline(drvCard);
        LinearLayout impRow = new LinearLayout(this);
        impRow.setPadding(dp(14), dp(10), dp(14), dp(10));
        TextView impBtn = makePillButton("Import Turnip Driver (.zip / .so)", COL_GLASS_LIGHT, COL_WHITE, COL_BORDER);
        impBtn.setOnClickListener(v -> pickDriverFile());
        impRow.addView(impBtn);
        drvCard.addView(impRow);
        leftCol.addView(drvCard);

        addSectionHeader(leftCol, "FEXCore CPU & Storage");
        LinearLayout cpuCard = makeGlassCard();
        LinearLayout mbRow = new LinearLayout(this);
        mbRow.setOrientation(LinearLayout.HORIZONTAL);
        mbRow.setGravity(Gravity.CENTER_VERTICAL);
        mbRow.setPadding(dp(14), dp(11), dp(14), dp(11));

        LinearLayout mbTxt = new LinearLayout(this);
        mbTxt.setOrientation(LinearLayout.VERTICAL);
        TextView mbT = new TextView(this);
        mbT.setText("Multiblock JIT Compilation");
        mbT.setTextColor(COL_WHITE);
        mbT.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        mbT.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        mbTxt.addView(mbT);
        TextView mbS = new TextView(this);
        mbS.setText("Higher x86-64 to ARM64 throughput");
        mbS.setTextColor(COL_MUTED);
        mbS.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10);
        mbTxt.addView(mbS);
        mbRow.addView(mbTxt, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        Switch mbSw = new Switch(this);
        mbSw.setChecked(fexMultiblock);
        mbSw.setOnCheckedChangeListener((b, checked) -> {
            fexMultiblock = checked;
            saveConfig();
        });
        mbRow.addView(mbSw);
        cpuCard.addView(mbRow);

        addHairline(cpuCard);
        addKeyValueRow(cpuCard, "Kernel Page Size",
                pageSizeBytes == 4096 ? "4096 B (OK)" : pageSizeBytes + " B",
                pageSizeBytes == 4096 ? COL_OK : COL_WARN);
        leftCol.addView(cpuCard);
        cols.addView(leftCol, leftLp);

        // Right column: Runtime Logs + Download Log
        LinearLayout rightCol = new LinearLayout(this);
        rightCol.setOrientation(LinearLayout.VERTICAL);
        LinearLayout.LayoutParams rightLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1.15f);

        addSectionHeader(rightCol, "Runtime Diagnostics & Logs");
        LinearLayout logCard = makeGlassCard();
        logCard.setPadding(dp(14), dp(14), dp(14), dp(14));

        LinearLayout logBtns = new LinearLayout(this);
        logBtns.setOrientation(LinearLayout.HORIZONTAL);

        TextView dlBtn = makePillButton("Download Log", COL_WHITE, COL_DARK_INK, 0);
        dlBtn.setOnClickListener(v -> exportLogToDownloads());
        logBtns.addView(dlBtn);

        TextView refBtn = makePillButton("Refresh", COL_GLASS_LIGHT, COL_WHITE, COL_BORDER);
        LinearLayout.LayoutParams rLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        rLp.leftMargin = dp(8);
        refBtn.setOnClickListener(v -> renderCurrentTab());
        logBtns.addView(refBtn, rLp);

        TextView clrBtn = makePillButton("Clear", COL_GLASS_LIGHT, COL_SUBTEXT, COL_BORDER);
        LinearLayout.LayoutParams cLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        cLp.leftMargin = dp(8);
        clrBtn.setOnClickListener(v -> {
            if (logFile.exists()) {
                //noinspection ResultOfMethodCallIgnored
                logFile.delete();
            }
            Toast.makeText(this, "Log cleared", Toast.LENGTH_SHORT).show();
            renderCurrentTab();
        });
        logBtns.addView(clrBtn, cLp);
        logCard.addView(logBtns);

        TextView logPreview = new TextView(this);
        logPreview.setText(readLogTail(8000));
        logPreview.setTextColor(0xFFCBD5E1);
        logPreview.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10);
        logPreview.setTypeface(Typeface.MONOSPACE);
        logPreview.setBackground(roundedRect(0xCC07090E, COL_BORDER, dp(10)));
        logPreview.setPadding(dp(10), dp(10), dp(10), dp(10));
        logPreview.setTextIsSelectable(true);
        LinearLayout.LayoutParams lpLog = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lpLog.topMargin = dp(10);
        logCard.addView(logPreview, lpLog);

        rightCol.addView(logCard);
        cols.addView(rightCol, rightLp);

        contentContainer.addView(cols);
    }

    // -------------------------------------------------------------------------
    // TAB 3: ABOUT (Two-column landscape: App & License left | Hardware right)
    // -------------------------------------------------------------------------

    private void renderAboutTab() {
        LinearLayout cols = new LinearLayout(this);
        cols.setOrientation(LinearLayout.HORIZONTAL);

        // Left column: Identity + Project
        LinearLayout leftCol = new LinearLayout(this);
        leftCol.setOrientation(LinearLayout.VERTICAL);
        LinearLayout.LayoutParams lLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
        lLp.rightMargin = dp(14);

        addSectionHeader(leftCol, "About VIXemu");
        LinearLayout aboutCard = makeGlassCard();
        aboutCard.setPadding(dp(16), dp(16), dp(16), dp(16));

        TextView title = new TextView(this);
        title.setText("VIXemu for Android");
        title.setTextColor(COL_WHITE);
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 18);
        title.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        aboutCard.addView(title);

        TextView desc = new TextView(this);
        desc.setText("Native single-process Xbox GDK compatibility layer for ARM64 Android powered by FEXCore JIT and Vulkan 1.2+.");
        desc.setTextColor(COL_SUBTEXT);
        desc.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        LinearLayout.LayoutParams dLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        dLp.topMargin = dp(6);
        dLp.bottomMargin = dp(14);
        aboutCard.addView(desc, dLp);

        TextView ghBtn = makePillButton("Open GitHub Repository", COL_WHITE, COL_DARK_INK, 0);
        ghBtn.setOnClickListener(v -> {
            try {
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(GITHUB_URL)));
            } catch (Exception ignored) {
                Toast.makeText(this, GITHUB_URL, Toast.LENGTH_LONG).show();
            }
        });
        aboutCard.addView(ghBtn, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT));
        leftCol.addView(aboutCard);

        addSectionHeader(leftCol, "Build");
        LinearLayout buildCard = makeGlassCard();
        addKeyValueRow(buildCard, "Version", "0.1.0 (Milestone 15)", COL_WHITE);
        addHairline(buildCard);
        addKeyValueRow(buildCard, "License", "GPL-3.0-or-later", COL_SUBTEXT);
        addHairline(buildCard);
        addKeyValueRow(buildCard, "Stack", "FEXCore · Vulkan 1.2 · Naga", COL_SUBTEXT);
        leftCol.addView(buildCard);
        cols.addView(leftCol, lLp);

        // Right column: Device Hardware Telemetry
        LinearLayout rightCol = new LinearLayout(this);
        rightCol.setOrientation(LinearLayout.VERTICAL);
        LinearLayout.LayoutParams rLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1.1f);

        addSectionHeader(rightCol, "Device Hardware");
        LinearLayout hwCard = makeGlassCard();
        addKeyValueRow(hwCard, "Model", Build.MANUFACTURER + " " + Build.MODEL, COL_WHITE);
        addHairline(hwCard);
        addKeyValueRow(hwCard, "SoC / ABI",
                (Build.VERSION.SDK_INT >= 31 ? Build.SOC_MODEL : Build.HARDWARE) + " · arm64-v8a", COL_WHITE);
        addHairline(hwCard);
        addKeyValueRow(hwCard, "CPU / Android", cpuCores + " cores · API " + Build.VERSION.SDK_INT, COL_SUBTEXT);
        addHairline(hwCard);
        addKeyValueRow(hwCard, "Vulkan API", vulkanVersionStr, vulkanMajor >= 1 ? COL_OK : COL_WARN);
        addHairline(hwCard);
        addProgressRow(hwCard, "Memory (RAM)",
                String.format(Locale.US, "%.1f / %.1f GB free", availRamGb, totalRamGb),
                totalRamGb > 0 ? (float) ((totalRamGb - availRamGb) / totalRamGb) : 0f);
        addHairline(hwCard);
        addProgressRow(hwCard, "Storage",
                String.format(Locale.US, "%.1f / %.1f GB free", freeStorageGb, totalStorageGb),
                totalStorageGb > 0 ? (float) ((totalStorageGb - freeStorageGb) / totalStorageGb) : 0f);
        rightCol.addView(hwCard);
        cols.addView(rightCol, rLp);

        contentContainer.addView(cols);
    }

    // -------------------------------------------------------------------------
    // Cover-art scanner & safe downscaled bitmap decoder
    // -------------------------------------------------------------------------

    private File findCoverImage(File folder) {
        if (folder == null || !folder.isDirectory()) return null;
        String[] preferred = {
                "cover", "poster", "boxart", "banner", "keyart", "hero",
                "background", "splash", "logo", "icon", "folder", "thumb"
        };
        List<File> dirsToCheck = new ArrayList<>();
        dirsToCheck.add(folder);
        for (String sub : new String[] { "Assets", "assets", "Images", "images", "Art", "art", "Media", "media" }) {
            File d = new File(folder, sub);
            if (d.isDirectory()) dirsToCheck.add(d);
        }

        File firstFallback = null;
        for (File dir : dirsToCheck) {
            File[] files = dir.listFiles();
            if (files == null) continue;
            Arrays.sort(files, Comparator.comparing(File::getName));
            for (File f : files) {
                if (!f.isFile()) continue;
                String lower = f.getName().toLowerCase(Locale.US);
                if (!isImageFile(lower)) continue;
                if (firstFallback == null) firstFallback = f;
                for (String key : preferred) {
                    if (lower.contains(key)) return f;
                }
            }
        }
        return firstFallback;
    }

    private boolean isImageFile(String lowerName) {
        return lowerName.endsWith(".png")
                || lowerName.endsWith(".jpg")
                || lowerName.endsWith(".jpeg")
                || lowerName.endsWith(".webp");
    }

    private Bitmap decodeCoverBitmap(File file, int maxDim) {
        String key = file.getAbsolutePath() + "@" + maxDim;
        if (coverCache.containsKey(key)) return coverCache.get(key);
        try {
            BitmapFactory.Options bounds = new BitmapFactory.Options();
            bounds.inJustDecodeBounds = true;
            BitmapFactory.decodeFile(file.getAbsolutePath(), bounds);
            if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null;

            int sample = 1;
            int longest = Math.max(bounds.outWidth, bounds.outHeight);
            while (longest / sample > maxDim) sample *= 2;

            BitmapFactory.Options opts = new BitmapFactory.Options();
            opts.inSampleSize = sample;
            opts.inPreferredConfig = Bitmap.Config.RGB_565;
            Bitmap bmp = BitmapFactory.decodeFile(file.getAbsolutePath(), opts);
            if (bmp != null) coverCache.put(key, bmp);
            return bmp;
        } catch (Exception ignored) {
            return null;
        }
    }

    // -------------------------------------------------------------------------
    // Log reader, Android Tombstone exporter & Download to Downloads/
    // -------------------------------------------------------------------------

    private String readLogTail(int maxChars) {
        if (!logFile.isFile()) {
            return "No runtime logs yet.\nTap PLAY on the Games tab, then return here to inspect or download the log.";
        }
        try (FileInputStream in = new FileInputStream(logFile)) {
            long len = logFile.length();
            if (len > maxChars) {
                //noinspection ResultOfMethodCallIgnored
                in.skip(len - maxChars);
            }
            byte[] buf = new byte[(int) Math.min(len, maxChars)];
            int n = in.read(buf);
            if (n <= 0) return "(empty log)";
            return new String(buf, 0, n, StandardCharsets.UTF_8);
        } catch (Exception e) {
            return "Failed reading log: " + e.getMessage();
        }
    }

    private String readLastSystemCrash() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return "";
        try {
            ActivityManager am = (ActivityManager) getSystemService(ACTIVITY_SERVICE);
            if (am == null) return "";
            List<ApplicationExitInfo> exits = am.getHistoricalProcessExitReasons(getPackageName(), 0, 3);
            if (exits == null || exits.isEmpty()) return "";
            StringBuilder sb = new StringBuilder();
            sb.append("\n=== Android System Exit Reasons ===\n");
            for (ApplicationExitInfo info : exits) {
                sb.append("reason=").append(info.getReason())
                  .append(" status/sig=").append(info.getStatus())
                  .append(" desc=").append(info.getDescription()).append("\n");
                if (info.getReason() != 5) continue;
                try (InputStream trace = info.getTraceInputStream()) {
                    if (trace != null) {
                        ByteArrayOutputStream baos = new ByteArrayOutputStream();
                        byte[] buf = new byte[16384];
                        int n;
                        while ((n = trace.read(buf)) > 0 && baos.size() < 512 * 1024) baos.write(buf, 0, n);
                        byte[] raw = baos.toByteArray();
                        StringBuilder run = new StringBuilder();
                        List<String> strs = new ArrayList<>();
                        for (byte b : raw) {
                            int c = b & 0xFF;
                            if (c >= 32 && c <= 126) run.append((char) c);
                            else {
                                if (run.length() >= 5) strs.add(run.toString());
                                run.setLength(0);
                            }
                        }
                        if (run.length() >= 5) strs.add(run.toString());
                        int printed = 0;
                        for (int idx = 0; idx < strs.size() && printed < 80; idx++) {
                            String s = strs.get(idx);
                            if (s.contains("victory_android") || s.contains("FEXCore") || s.contains("vixemu")
                                    || s.contains("SIGSEGV") || s.contains("null pointer")) {
                                int from = Math.max(0, idx - 1);
                                int to = Math.min(strs.size(), idx + 3);
                                for (int k = from; k < to; k++) {
                                    sb.append("  ").append(strs.get(k)).append("\n");
                                    printed++;
                                }
                                sb.append("---\n");
                            }
                        }
                    }
                } catch (Exception ignored) { }
            }
            return sb.toString();
        } catch (Exception e) {
            return "\n[exit-info error: " + e.getMessage() + "]\n";
        }
    }

    private String buildFullExportLog() {
        StringBuilder sb = new StringBuilder();
        sb.append("VIXemu Runtime Log Export\n");
        sb.append("Device: ").append(Build.MANUFACTURER).append(" ").append(Build.MODEL).append("\n");
        sb.append("Android API: ").append(Build.VERSION.SDK_INT).append(" | PageSize: ").append(pageSizeBytes).append("\n");
        sb.append("Vulkan: ").append(vulkanVersionStr).append(" | Driver: ").append(selectedDriver).append("\n");
        sb.append("Selected GameDir: ").append(selectedGameDir).append("\n");
        sb.append("Selected Exe: ").append(selectedExePath).append("\n");
        sb.append("------------------------------------------------------------\n");
        sb.append(readLogTail(256 * 1024));
        sb.append(readLastSystemCrash());
        return sb.toString();
    }

    private void exportLogToDownloads() {
        String stamp = new SimpleDateFormat("yyyyMMdd_HHmmss", Locale.US).format(new Date());
        String filename = "VIXemu_log_" + stamp + ".txt";
        byte[] payload = buildFullExportLog().getBytes(StandardCharsets.UTF_8);

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            try {
                ContentValues values = new ContentValues();
                values.put(MediaStore.Downloads.DISPLAY_NAME, filename);
                values.put(MediaStore.Downloads.MIME_TYPE, "text/plain");
                values.put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS);
                Uri uri = getContentResolver().insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values);
                if (uri != null) {
                    try (OutputStream out = getContentResolver().openOutputStream(uri)) {
                        if (out != null) {
                            out.write(payload);
                            out.flush();
                            Toast.makeText(this, "Saved to Downloads/" + filename, Toast.LENGTH_LONG).show();
                            return;
                        }
                    }
                }
            } catch (Exception ignored) { }
        }

        Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("text/plain");
        intent.putExtra(Intent.EXTRA_TITLE, filename);
        try {
            startActivityForResult(intent, REQ_EXPORT_LOG_DOC);
        } catch (Exception e) {
            Toast.makeText(this, "Export failed: " + e.getMessage(), Toast.LENGTH_LONG).show();
        }
    }

    // -------------------------------------------------------------------------
    // Library scanner, Turnip extractor, config persistence, and native launch
    // -------------------------------------------------------------------------

    private List<GameEntry> scanGameLibrary() {
        List<GameEntry> out = new ArrayList<>();
        Set<String> seen = new LinkedHashSet<>();

        for (String path : registeredFolders) {
            File dir = new File(path);
            if (dir.isDirectory() && seen.add(dir.getAbsolutePath())) {
                out.add(inspectGameFolder(dir));
            }
        }

        File defaultRoot = new File(Environment.getExternalStorageDirectory(), "VIXemu/Games");
        if (defaultRoot.isDirectory()) {
            File[] subs = defaultRoot.listFiles();
            if (subs != null) {
                Arrays.sort(subs, Comparator.comparing(File::getName));
                for (File sub : subs) {
                    if (sub.isDirectory() && seen.add(sub.getAbsolutePath())) {
                        out.add(inspectGameFolder(sub));
                    }
                }
            }
        }
        return out;
    }

    private GameEntry inspectGameFolder(File dir) {
        GameEntry g = new GameEntry();
        g.folder = dir;
        g.title = dir.getName();
        g.coverImage = findCoverImage(dir);

        File[] files = dir.listFiles();
        if (files != null) {
            Arrays.sort(files, Comparator.comparing(File::getName));
            g.assetCount = files.length;
            for (File f : files) {
                if (f.isFile() && f.getName().toLowerCase(Locale.US).endsWith(".exe")) {
                    g.exe = f;
                    g.exeBytes = f.length();
                    g.peValid = checkPeMagic(f);
                    break;
                }
            }
        }
        return g;
    }

    private boolean checkPeMagic(File f) {
        try (FileInputStream in = new FileInputStream(f)) {
            byte[] hdr = new byte[2];
            return in.read(hdr) == 2 && hdr[0] == 'M' && hdr[1] == 'Z';
        } catch (Exception ignored) {
            return false;
        }
    }

    private GameEntry resolveSelectedGame(List<GameEntry> games) {
        for (GameEntry g : games) {
            if (g.folder.getAbsolutePath().equals(selectedGameDir)) return g;
        }
        if (!games.isEmpty()) {
            GameEntry first = games.get(0);
            selectedGameDir = first.folder.getAbsolutePath();
            selectedExePath = first.exe != null ? first.exe.getAbsolutePath() : "";
            return first;
        }
        return null;
    }

    private void pickGameFolder() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        try {
            startActivityForResult(intent, REQ_PICK_GAME_FOLDER);
        } catch (Exception e) {
            Toast.makeText(this, "Folder picker unavailable", Toast.LENGTH_SHORT).show();
        }
    }

    private void pickDriverFile() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        try {
            startActivityForResult(intent, REQ_PICK_DRIVER);
        } catch (Exception e) {
            Toast.makeText(this, "File picker unavailable", Toast.LENGTH_SHORT).show();
        }
    }

    private void requestAllFilesPermission() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try {
                Intent i = new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                        Uri.parse("package:" + getPackageName()));
                startActivity(i);
            } catch (Exception e) {
                startActivity(new Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION));
            }
        }
    }

    @Override
    protected void onActivityResult(int req, int res, Intent data) {
        super.onActivityResult(req, res, data);
        if (res != RESULT_OK || data == null || data.getData() == null) return;
        Uri uri = data.getData();

        if (req == REQ_PICK_GAME_FOLDER) {
            String realPath = resolveTreeUriToPath(uri);
            if (realPath != null) {
                registeredFolders.add(realPath);
                selectedGameDir = realPath;
                GameEntry g = inspectGameFolder(new File(realPath));
                selectedExePath = g.exe != null ? g.exe.getAbsolutePath() : "";
                saveConfig();
                Toast.makeText(this, "Added: " + g.title, Toast.LENGTH_SHORT).show();
                renderCurrentTab();
            } else {
                Toast.makeText(this, "Could not resolve folder path", Toast.LENGTH_LONG).show();
            }
        } else if (req == REQ_PICK_DRIVER) {
            String name = queryFileName(uri);
            if (name == null || name.isEmpty()) name = "custom_driver.zip";
            File dst = new File(driversDir, name);
            try (InputStream in = getContentResolver().openInputStream(uri);
                 OutputStream out = new FileOutputStream(dst)) {
                if (in != null) {
                    byte[] buf = new byte[16384];
                    int n;
                    while ((n = in.read(buf)) > 0) out.write(buf, 0, n);
                    String extractedSo = extractTurnipSo(dst);
                    selectedDriver = name;
                    selectedDriverSo = extractedSo != null ? extractedSo : "";
                    saveConfig();
                    Toast.makeText(this,
                            extractedSo != null ? "Turnip driver ready: " + name : "Driver imported: " + name,
                            Toast.LENGTH_SHORT).show();
                    renderCurrentTab();
                }
            } catch (Exception e) {
                Toast.makeText(this, "Import failed: " + e.getMessage(), Toast.LENGTH_LONG).show();
            }
        } else if (req == REQ_EXPORT_LOG_DOC) {
            try (OutputStream out = getContentResolver().openOutputStream(uri)) {
                if (out != null) {
                    out.write(buildFullExportLog().getBytes(StandardCharsets.UTF_8));
                    Toast.makeText(this, "Log exported", Toast.LENGTH_SHORT).show();
                }
            } catch (Exception e) {
                Toast.makeText(this, "Export failed: " + e.getMessage(), Toast.LENGTH_LONG).show();
            }
        }
    }

    private String resolveTreeUriToPath(Uri treeUri) {
        try {
            String docId = DocumentsContract.getTreeDocumentId(treeUri);
            String[] parts = docId.split(":", 2);
            if (parts.length == 2 && "primary".equalsIgnoreCase(parts[0])) {
                return Environment.getExternalStorageDirectory().getAbsolutePath() + "/" + parts[1];
            }
            if (parts.length == 1 && "primary".equalsIgnoreCase(parts[0])) {
                return Environment.getExternalStorageDirectory().getAbsolutePath();
            }
        } catch (Exception ignored) { }
        return null;
    }

    private String queryFileName(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, null, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) return c.getString(idx);
            }
        } catch (Exception ignored) { }
        return null;
    }

    private String extractTurnipSo(File archive) {
        String lower = archive.getName().toLowerCase(Locale.US);
        if (lower.endsWith(".so")) return archive.getAbsolutePath();
        if (!lower.endsWith(".zip")) return null;
        File outDir = new File(driversDir, archive.getName() + "_unpacked");
        //noinspection ResultOfMethodCallIgnored
        outDir.mkdirs();
        String foundSo = null;
        try (ZipInputStream zin = new ZipInputStream(new FileInputStream(archive))) {
            ZipEntry entry;
            byte[] buf = new byte[16384];
            while ((entry = zin.getNextEntry()) != null) {
                if (entry.isDirectory()) continue;
                String baseName = new File(entry.getName()).getName();
                if (!baseName.toLowerCase(Locale.US).endsWith(".so")) continue;
                File outFile = new File(outDir, baseName);
                try (FileOutputStream fos = new FileOutputStream(outFile)) {
                    int n;
                    while ((n = zin.read(buf)) > 0) fos.write(buf, 0, n);
                }
                if (foundSo == null || baseName.toLowerCase(Locale.US).contains("vulkan")) {
                    foundSo = outFile.getAbsolutePath();
                }
            }
        } catch (Exception ignored) { }
        return foundSo;
    }

    private String findDriverSoFor(String driverName) {
        File direct = new File(driversDir, driverName);
        if (direct.isFile() && driverName.toLowerCase(Locale.US).endsWith(".so")) {
            return direct.getAbsolutePath();
        }
        File unpacked = new File(driversDir, driverName + "_unpacked");
        if (unpacked.isDirectory()) {
            File[] files = unpacked.listFiles();
            if (files != null) {
                for (File f : files) {
                    if (f.isFile() && f.getName().toLowerCase(Locale.US).endsWith(".so")) {
                        return f.getAbsolutePath();
                    }
                }
            }
        }
        return direct.isFile() ? extractTurnipSo(direct) : "";
    }

    private List<String> listAvailableDrivers() {
        List<String> list = new ArrayList<>();
        list.add(SYSTEM_DRIVER);
        File[] files = driversDir.listFiles();
        if (files != null) {
            Arrays.sort(files, Comparator.comparing(File::getName));
            for (File f : files) {
                if (f.isFile()) list.add(f.getName());
            }
        }
        return list;
    }

    private void appendLauncherLog(String msg) {
        try {
            //noinspection ResultOfMethodCallIgnored
            victoryDir.mkdirs();
            String line = "[" + (System.currentTimeMillis() / 1000L) + "] [LAUNCHER] " + msg + "\n";
            try (FileOutputStream out = new FileOutputStream(logFile, true)) {
                out.write(line.getBytes(StandardCharsets.UTF_8));
            }
        } catch (Exception ignored) { }
    }

    private void launchRuntime() {
        saveConfig();
        appendLauncherLog("Tap Play -> preflight System.loadLibrary(victory_android)");
        try {
            System.loadLibrary("victory_android");
            appendLauncherLog("libvictory_android.so loaded cleanly -> starting NativeActivity");
            startActivity(new Intent(this, NativeActivity.class));
        } catch (Throwable t) {
            appendLauncherLog("FATAL dlopen/loadLibrary failed: " + t.getClass().getSimpleName() + ": " + t.getMessage());
            Toast.makeText(this, "Native load failed — see Runtime Logs", Toast.LENGTH_LONG).show();
            currentTab = Tab.SETTINGS;
            renderCurrentTab();
        }
    }

    private void loadSavedConfig() {
        if (!configFile.isFile()) return;
        try (FileInputStream in = new FileInputStream(configFile)) {
            byte[] buf = new byte[(int) Math.min(configFile.length(), 65536)];
            int n = in.read(buf);
            if (n <= 0) return;
            String text = new String(buf, 0, n, StandardCharsets.UTF_8);
            for (String line : text.split("\n")) {
                int eq = line.indexOf('=');
                if (eq <= 0) continue;
                String k = line.substring(0, eq).trim();
                String v = line.substring(eq + 1).trim();
                switch (k) {
                    case "game_dir": selectedGameDir = v; break;
                    case "exe": selectedExePath = v; break;
                    case "driver": if (!v.isEmpty()) selectedDriver = v; break;
                    case "driver_so": selectedDriverSo = v; break;
                    case "multiblock": fexMultiblock = !"false".equalsIgnoreCase(v); break;
                    case "folder": if (!v.isEmpty()) registeredFolders.add(v); break;
                    default: break;
                }
            }
        } catch (Exception ignored) { }
    }

    private void saveConfig() {
        StringBuilder sb = new StringBuilder();
        sb.append("game_dir=").append(selectedGameDir).append('\n');
        sb.append("exe=").append(selectedExePath).append('\n');
        sb.append("driver=").append(selectedDriver).append('\n');
        sb.append("driver_so=").append(selectedDriverSo).append('\n');
        sb.append("multiblock=").append(fexMultiblock).append('\n');
        for (String f : registeredFolders) {
            sb.append("folder=").append(f).append('\n');
        }
        try (FileOutputStream out = new FileOutputStream(configFile)) {
            out.write(sb.toString().getBytes(StandardCharsets.UTF_8));
        } catch (Exception ignored) { }
    }

    private void probeHardwareSpecs() {
        pageSizeBytes = Os.sysconf(OsConstants._SC_PAGESIZE);
        cpuCores = Runtime.getRuntime().availableProcessors();

        ActivityManager am = (ActivityManager) getSystemService(ACTIVITY_SERVICE);
        if (am != null) {
            ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
            am.getMemoryInfo(mi);
            totalRamGb = mi.totalMem / (1024.0 * 1024.0 * 1024.0);
            availRamGb = mi.availMem / (1024.0 * 1024.0 * 1024.0);
        }

        StatFs stat = new StatFs(Environment.getDataDirectory().getPath());
        totalStorageGb = (stat.getBlockCountLong() * (double) stat.getBlockSizeLong()) / (1024.0 * 1024.0 * 1024.0);
        freeStorageGb = (stat.getAvailableBlocksLong() * (double) stat.getBlockSizeLong()) / (1024.0 * 1024.0 * 1024.0);

        vulkanVersionStr = "Unavailable";
        vulkanMajor = 0;
        PackageManager pm = getPackageManager();
        for (FeatureInfo fi : pm.getSystemAvailableFeatures()) {
            if (PackageManager.FEATURE_VULKAN_HARDWARE_VERSION.equals(fi.name)) {
                int v = fi.version;
                vulkanMajor = (v >> 22) & 0x3FF;
                int minor = (v >> 12) & 0x3FF;
                int patch = v & 0xFFF;
                vulkanVersionStr = String.format(Locale.US, "Vulkan %d.%d.%d", vulkanMajor, minor, patch);
                break;
            }
        }
    }

    // -------------------------------------------------------------------------
    // UI helpers
    // -------------------------------------------------------------------------

    private void addSectionHeader(LinearLayout parent, String title) {
        TextView tv = new TextView(this);
        tv.setText(title.toUpperCase(Locale.US));
        tv.setTextColor(COL_MUTED);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10);
        tv.setLetterSpacing(0.10f);
        tv.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.topMargin = dp(12);
        lp.bottomMargin = dp(6);
        parent.addView(tv, lp);
    }

    private LinearLayout makeGlassCard() {
        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setBackground(roundedRect(COL_GLASS, COL_BORDER, dp(14)));
        clipRounded(card, dp(14));
        card.setElevation(dp(4));
        return card;
    }

    private void addHairline(LinearLayout parent) {
        View v = new View(this);
        v.setBackgroundColor(COL_BORDER);
        parent.addView(v, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(1)));
    }

    private void addKeyValueRow(LinearLayout parent, String key, String value, int valueColor) {
        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(dp(14), dp(10), dp(14), dp(10));

        TextView kTv = new TextView(this);
        kTv.setText(key);
        kTv.setTextColor(COL_SUBTEXT);
        kTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        row.addView(kTv, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        TextView vTv = new TextView(this);
        vTv.setText(value);
        vTv.setTextColor(valueColor);
        vTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        vTv.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        row.addView(vTv);
        parent.addView(row);
    }

    private void addProgressRow(LinearLayout parent, String label, String readout, float usedRatio) {
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(dp(14), dp(10), dp(14), dp(10));

        LinearLayout top = new LinearLayout(this);
        top.setOrientation(LinearLayout.HORIZONTAL);
        TextView lTv = new TextView(this);
        lTv.setText(label);
        lTv.setTextColor(COL_SUBTEXT);
        lTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        top.addView(lTv, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        TextView rTv = new TextView(this);
        rTv.setText(readout);
        rTv.setTextColor(COL_WHITE);
        rTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        top.addView(rTv);
        box.addView(top);

        FrameLayout track = new FrameLayout(this);
        track.setBackground(roundedRect(0x55FFFFFF, 0, dp(3)));
        LinearLayout.LayoutParams trLp = new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(4));
        trLp.topMargin = dp(7);

        float clamped = Math.max(0.02f, Math.min(1f, usedRatio));
        View fill = new View(this);
        fill.setBackground(roundedRect(COL_WHITE, 0, dp(3)));
        LinearLayout barWrap = new LinearLayout(this);
        barWrap.setOrientation(LinearLayout.HORIZONTAL);
        barWrap.addView(fill, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, clamped));
        barWrap.addView(new View(this), new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 1f - clamped));
        track.addView(barWrap, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        box.addView(track, trLp);
        parent.addView(box);
    }

    private TextView makePillButton(String text, int bgColor, int textColor, int borderColor) {
        TextView btn = new TextView(this);
        btn.setText(text);
        btn.setTextColor(textColor);
        btn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        btn.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        btn.setBackground(roundedRect(bgColor, borderColor, dp(22)));
        btn.setPadding(dp(16), dp(8), dp(16), dp(8));
        btn.setGravity(Gravity.CENTER);
        return btn;
    }

    private GradientDrawable roundedRect(int fill, int stroke, int radiusPx) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(fill);
        d.setCornerRadius(radiusPx);
        if (stroke != 0) d.setStroke(dp(1), stroke);
        return d;
    }

    private void clipRounded(View view, final int radiusPx) {
        view.setOutlineProvider(new ViewOutlineProvider() {
            @Override
            public void getOutline(View v, Outline outline) {
                outline.setRoundRect(0, 0, v.getWidth(), v.getHeight(), radiusPx);
            }
        });
        view.setClipToOutline(true);
    }

    private String makeInitials(String name) {
        if (name == null || name.isEmpty()) return "VX";
        String[] parts = name.trim().split("[\\s_\\-]+");
        if (parts.length >= 2) {
            return ("" + parts[0].charAt(0) + parts[1].charAt(0)).toUpperCase(Locale.US);
        }
        return name.substring(0, Math.min(2, name.length())).toUpperCase(Locale.US);
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }
}
