# API de relatos do Janjinha

Por padrão, o Janjinha envia o relatório por POST para
https://janjinha-bug-report.arthuuu.workers.dev. Quem relata usa apenas o aplicativo. A credencial
do GitHub fica no serviço que cria a issue.

## Configurar outro endpoint

Defina a variável REPORT_ENDPOINT_URL antes de iniciar o cliente.

    REPORT_ENDPOINT_URL=https://SEU-WORKER.workers.dev ./janjinha

No Windows, inicie pelo PowerShell após definir o endereço para o processo.

    $env:REPORT_ENDPOINT_URL = "https://SEU-WORKER.workers.dev"
    & "$env:ProgramFiles\Janjinha\Janjinha.exe"

## Contrato HTTP

O POST usa Content-Type application/json. Os campos são title (opcional), description
(obrigatória), meta (com os, version e logFile) e log (o texto sanitizado). Use apenas o nome
do arquivo em logFile. Em caso de sucesso, retorne um status 2xx e o objeto
{"ok":true,"issue_url":"https://github.com/OWNER/REPO/issues/123"}.

Use o cabeçalho Retry-After em respostas 429 para informar a espera em segundos.
O cliente mantém a cópia local e permite abrir ou salvar a descrição nela explicitamente.

## Implantar uma cópia do Worker

1. Crie um namespace KV e copie o exemplo de configuração.

       npm install
       npx wrangler login
       npx wrangler kv namespace create RATE_LIMIT
       cp wrangler.toml.example wrangler.toml

2. Preencha o ID do namespace e o repositório de destino em wrangler.toml. No Worker, grave um
   token fine-grained com acesso ao repositório e permissão **Issues: Read and write**.

       npx wrangler secret put GITHUB_TOKEN
       npm run deploy

O exemplo limita o volume por IP e aceita até 96 KiB no POST e 60 KiB no texto da issue. Em
repositórios públicos, o link retornado pode ser acompanhado sem login.
