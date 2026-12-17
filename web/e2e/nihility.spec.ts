import { expect, test } from '@playwright/test';

const REQUIRED_BROWSER_TOKENS = [
  'html5ever',
  'taffy',
  'boa_engine',
  'quinn',
  'h3',
  'h2',
  'Quad9',
  'Cloudflare',
  'Mullvad',
  'socks5h://',
  'FilterEngine',
  'MV2/MV3',
  '*.user.js',
  'wgpu',
  'naga',
  'AV1',
  'VP9',
  'Opus',
  'HLS',
  '--features h264',
  'str0m',
  'Auto Dark Mode',
  'Reader Mode',
  'F12',
  'Argon2id',
  'AES-256-GCM',
  'WebDAV',
] as const;

let pageErrors: string[] = [];
let consoleErrors: string[] = [];

test.beforeEach(async ({ page }) => {
  pageErrors = [];
  consoleErrors = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
});

test.afterEach(async () => {
  expect(pageErrors, 'Expected zero uncaught page errors').toEqual([]);
  expect(consoleErrors, 'Expected zero console errors').toEqual([]);
});

test.describe('Nihility v3.0.2 Swiss-Editorial Live Motion E2E', () => {
  test('renders motive field canvas, hero specs, and logo without errors', async ({ page }) => {
    await page.goto('/');

    const heroTitle = page.locator('h1');
    await expect(heroTitle).toBeVisible();
    await expect(heroTitle).toContainText('zero trace.');

    const logo = page.locator('img.brand-logo');
    await expect(logo).toBeVisible();
    const logoLoaded = await logo.evaluate((img: HTMLImageElement) => img.complete && img.naturalWidth > 0);
    expect(logoLoaded).toBe(true);

    const canvas = page.locator('canvas.motive-canvas');
    await expect(canvas).toBeAttached();
    const box = await canvas.boundingBox();
    expect(box?.width ?? 0).toBeGreaterThan(0);
    expect(box?.height ?? 0).toBeGreaterThan(0);
  });

  test('navigates sections, explores 5 architecture stages, and drives interactive browser mockup', async ({
    page,
  }) => {
    await page.goto('/');

    const collected: string[] = [];
    collected.push(await page.locator('#hero').innerText());

    await page.getByRole('button', { name: 'Architecture', exact: true }).click();
    await expect(page.locator('#structure h2')).toBeVisible();

    const stageTabs = page.locator('.arch-stage-btn');
    const stageCount = await stageTabs.count();
    expect(stageCount).toBe(5);
    for (let i = 0; i < stageCount; i++) {
      await stageTabs.nth(i).click();
      collected.push(await page.locator('.arch-detail').innerText());
    }

    await page.getByRole('button', { name: 'Browser', exact: true }).click();
    await expect(page.locator('#browser h2')).toBeVisible();
    collected.push(await page.locator('.mockup-omnibox').innerText());

    const browserTabs = [
      'about:shield',
      'HTTP/3 & Tor',
      'Extensions',
      'Media & GPU',
      'F12 DevTools',
      'about:vault',
    ];
    for (const tab of browserTabs) {
      await page.getByRole('tab', { name: tab }).click();
      collected.push(await page.locator('#browser').innerText());
    }

    await page.getByRole('button', { name: 'Auto Dark Mode' }).click();
    await expect(page.locator('.mockup-shell')).toHaveClass(/is-daylight/);
    await page.getByRole('button', { name: 'Reader Mode' }).click();
    await expect(page.locator('.mockup-viewport')).toHaveClass(/is-reader/);

    const combined = collected.join('\n');
    for (const token of REQUIRED_BROWSER_TOKENS) {
      expect(combined, `Expected token "${token}"`).toContain(token);
    }

    await page.getByRole('button', { name: 'xyanncat', exact: true }).click();
    await expect(page.locator('#creator')).toContainText('Dev cat');
    await expect(page.locator('#creator')).toContainText('@xyanncat');
    await expect(page.getByRole('link', { name: 'github.com/xyanncat' })).toHaveAttribute(
      'href',
      'https://github.com/xyanncat'
    );
    const pfpLoaded = await page
      .locator('img.creator-avatar-img')
      .evaluate((img: HTMLImageElement) => img.complete && img.naturalWidth > 0);
    expect(pfpLoaded).toBe(true);
  });

  test('download section stays solid with zero bare repo links and switches OS targets', async ({
    page,
  }) => {
    await page.goto('/');

    await page.getByRole('button', { name: 'Download', exact: true }).click();
    const downloadPanel = page.locator('.download-panel');
    await expect(downloadPanel).toBeVisible();
    const opacity = await downloadPanel.evaluate((el) => Number(getComputedStyle(el).opacity));
    expect(opacity).toBeGreaterThan(0.95);

    const winInstaller = page.getByRole('link', { name: /Download Installer \(\.exe\)/i });
    await expect(winInstaller).toHaveAttribute(
      'href',
      'https://github.com/xyanncat/Nihility/releases/download/v3.0.2/nihility-installer-windows-x86_64.exe'
    );

    await expect(page.locator('a[href="https://github.com/xyanncat/Nihility"]')).toHaveCount(0);

    await page.getByRole('tab', { name: 'Linux x64' }).click();
    const debInstaller = page.getByRole('link', { name: /Download Installer \(\.deb\)/i });
    await expect(debInstaller).toHaveAttribute(
      'href',
      'https://github.com/xyanncat/Nihility/releases/download/v3.0.2/nihility-installer-linux-x86_64.deb'
    );
    const elfInstaller = page.getByRole('link', { name: /Universal Linux Binary/i });
    await expect(elfInstaller).toHaveAttribute(
      'href',
      'https://github.com/xyanncat/Nihility/releases/download/v3.0.2/nihility-installer-linux-x86_64'
    );

    await page.getByRole('tab', { name: 'Build From Source' }).click();
    await expect(page.locator('.cmd-box')).toContainText('cargo run --release');
  });
});
