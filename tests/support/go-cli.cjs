// Node is used as an isolated native executable when the local machine lacks Go.
// CI requires the actual Go SDK and does not enter this test-double path.
const fs = require('node:fs');
const path = require('node:path');
const ini = require(require.resolve('ini', {
  paths: [path.dirname(process.env.DEV_ACCEL_NATIVE_NPM_CLI)],
}));
const args = process.argv.slice(2);
const file = process.env.GOENV;
if (args[0] === 'GOENV') {
  process.stdout.write(file + '\n');
} else {
  const config = fs.existsSync(file) ? ini.parse(fs.readFileSync(file, 'utf8')) : {};
  if (args[0] === '-w') {
    const value = args[1];
    config.GOPROXY = value.slice(value.indexOf('=') + 1);
  } else if (args[0] === '-u') {
    delete config.GOPROXY;
  } else {
    process.exit(1);
  }
  fs.writeFileSync(file, ini.stringify(config));
}
process.exit(0);
