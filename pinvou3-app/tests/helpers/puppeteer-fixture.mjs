import puppeteer, { launch as puppeteerLaunch } from 'puppeteer-core';
import { launchBrowser } from './browser-fixture.mjs';
export const launch = options => launchBrowser(puppeteerLaunch.bind(puppeteer), options);
