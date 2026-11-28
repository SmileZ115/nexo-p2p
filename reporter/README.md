# API de relatos do Janjinha

O cliente envia um POST JSON para o endereço HTTPS definido em `REPORT_ENDPOINT_URL`. O Worker
recebe o relato, monta a issue e devolve `issue_url`. A conta e a credencial usada para criar a
issue são do serviço. Quem relata usa apenas o Janjinha.

## Implantação no Cloudflare Workers

1. Prepare o Worker e o namespace KV. O plano gratuito fornece um endereço `workers.dev`.

   ```sh
   npm install
   npx wrangler login
   npx wrangler kv namespace create RATE_LIMIT
   cp wrangler.toml.example wrangler.toml
   ```

2. Informe o ID do namespace e o repositório de destino em `wrangler.toml`. Guarde o token de
   GitHub apenas no secret do Worker. Use um token fine-grained com acesso ao repositório
   selecionado e permissão **Issues: Read and write**.

   ```sh
   npx wrangler secret put GITHUB_TOKEN
   npm run deploy
   ```

3. Defina o endereço completo ao iniciar o cliente. Também é possível fornecer apenas o endereço
   durante a compilação para usá-lo como padrão da distribuição.

   ```sh
   REPORT_ENDPOINT_URL=https://SEU-WORKER.workers.dev/v1/reports ./janjinha
   ```

No Windows, inicie pelo PowerShell após definir o endereço para o processo.

```powershell
$env:REPORT_ENDPOINT_URL = "https://SEU-WORKER.workers.dev/v1/reports"
& "$env:ProgramFiles\Janjinha\Janjinha.exe"
```

O endpoint público usa limite por IP via KV. Se quiser uma entrada restrita, configure também
`CLIENT_TOKEN` no Worker e forneça o mesmo valor ao cliente em `JANJINHA_REPORT_API_TOKEN` em
tempo de execução. Use uma credencial de entrada independente da credencial do GitHub.

## Contrato HTTP

O cliente envia `title`, `description`, `app`, `version`, `system` e `log`. O objeto `system`
contém `os`, `architecture` e `environment` (categorias mapeadas para listas de detalhes).
A descrição e os logs passam pela sanitização do Janjinha antes do POST. Em caso de sucesso,
retorne um status 2xx com um JSON contendo `issue_url`, um link HTTPS para uma issue no GitHub.
Use o cabeçalho `Retry-After` em respostas 429 para informar a espera em segundos.

O Worker incorporado aceita até 96 KiB no POST e 60 KiB no texto da issue. Em repositórios
públicos, o link retornado pode ser acompanhado diretamente sem login.
