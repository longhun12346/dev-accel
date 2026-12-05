// Test double for failure injection; use npm's own bundled INI parser.
const fs = require('node:fs');
const path = require('node:path');
const ini = require(require.resolve('ini', {
  paths: [path.dirname(process.env.DEV_ACCEL_NATIVE_NPM_CLI)],
}));
const args = process.argv.slice(2);
const file = args.find(a => a.startsWith('--userconfig='))?.slice('--userconfig='.length)
  || process.env.NPM_CONFIG_USERCONFIG;
if (args.includes('get')) {
  process.stdout.write(file + '\n');
  process.exit(0);
}
const config = fs.existsSync(file) ? ini.parse(fs.readFileSync(file, 'utf8')) : {};
if (args.includes('set')) {
  const value = args[args.indexOf('set') + 2];
  if (!value.includes('npmmirror') && process.env.DEV_ACCEL_FAIL_RESTORE) process.exit(1);
  config.registry = value;
  fs.writeFileSync(file, ini.stringify(config));
  if (value.includes('npmmirror') && process.env.DEV_ACCEL_FAIL_AFTER_WRITE) process.exit(1);
} else {
  if (process.env.DEV_ACCEL_FAIL_RESTORE) process.exit(1);
  delete config.registry;
  fs.writeFileSync(file, ini.stringify(config));
}
