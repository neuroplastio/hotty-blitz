// Read the supplied prototype's data and geometry without a web view.
const fs = require('node:fs')
const vm = require('node:vm')
const root = process.argv[2]
const context = vm.createContext({})
for (const name of ['geometry', 'fixtures', 'panes']) {
  vm.runInContext(fs.readFileSync(root + '/' + name + '.js', 'utf8'), context)
}
if (process.argv[3]) {
  context.order = JSON.parse(process.argv[3])
  vm.runInContext("for (const [key, ids] of Object.entries(order)) pods[key].children = ids", context)
}
console.log(vm.runInContext(`JSON.stringify({
  pods, sides, programs, paths, roots, parentOf, samples,
  tree: TreeGeometry.arrange(roots, kids),
  text: Object.fromEntries(Object.keys(pods).map(id => [id, output(id, '')])),
  build: output('api', 'Build log'), shell: output('api', 'Shell')
})`, context))
